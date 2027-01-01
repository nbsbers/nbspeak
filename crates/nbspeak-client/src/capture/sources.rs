//! 基于 Rune `ScreenSource::list` / `thumbnail` 的屏幕来源枚举与缩略图适配。
//!
//! Rune 的枚举与缩略图接口都是回调式异步（内部在后台线程执行），本模块提供阻塞封装
//! [`list_sources`] / [`load_thumbnail`]（带超时），以及保持异步的原生回调接口
//! [`list_sources_async`] / [`load_thumbnail_async`]。缩略图被转换为普通 RGBA 字节，
//! 同时提供转回 `rune::Pixels` 的便利方法。

use std::sync::Once;
use std::sync::mpsc;
use std::time::Duration;

use rune::media::{
    ScreenListOptions, ScreenSource, ScreenSourceInfo, ScreenSourceKind,
};
use rune::Pixels;

/// 来源类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// 整个显示器。
    Monitor,
    /// 单个窗口。
    Window,
}

/// 可共享的屏幕来源条目（供来源选择器与采集层使用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenSourceEntry {
    /// Rune 来源 ID（例如 `display:\\.\DISPLAY1` 或 `window:12345`）。
    pub id: String,
    /// 展示标题（显示器名称或窗口标题）。
    pub title: String,
    /// 显示器或窗口。
    pub kind: SourceKind,
    /// 平台句柄标识：窗口为 HWND 截断值，显示器为 HMONITOR 值（若已知）。
    pub handle: Option<isize>,
}

/// 缩略图图像（RGBA8，行主序，opaque alpha 由 Rune 提供）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbnailImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl ThumbnailImage {
    /// 转换为 Rune 图像句柄，便于直接交给 UI 渲染。
    pub fn to_rune_pixels(&self) -> Pixels {
        Pixels::from_rgba(self.width, self.height, self.rgba.clone())
    }
}

/// 来源枚举/缩略图默认超时。
pub const SOURCE_LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// 缩略图默认边长上限。
pub const DEFAULT_THUMBNAIL_SIZE: u32 = 320;

/// 用于纯适配与测试的原始来源描述。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDescriptor {
    pub id: String,
    pub title: String,
    pub kind: SourceKind,
    pub handle: Option<isize>,
}

/// 纯适配：把原始描述转换为 [`ScreenSourceEntry`] 列表；空列表返回清晰错误。
pub fn map_sources(
    descriptors: impl IntoIterator<Item = SourceDescriptor>,
) -> Result<Vec<ScreenSourceEntry>, String> {
    let mut out = Vec::new();
    for descriptor in descriptors {
        let id = descriptor.id.trim().to_owned();
        if id.is_empty() {
            continue;
        }
        let title = if descriptor.title.trim().is_empty() {
            id.clone()
        } else {
            descriptor.title.trim().to_owned()
        };
        out.push(ScreenSourceEntry {
            id,
            title,
            kind: descriptor.kind,
            handle: descriptor.handle,
        });
    }
    if out.is_empty() {
        return Err("未找到可共享的显示器或窗口".to_string());
    }
    Ok(out)
}

fn descriptor_from_info(info: &ScreenSourceInfo) -> SourceDescriptor {
    let kind = match info.kind() {
        ScreenSourceKind::Display => SourceKind::Monitor,
        ScreenSourceKind::Window => SourceKind::Window,
    };
    let handle = match kind {
        SourceKind::Window => info
            .window_number()
            .map(|number| number as usize as isize)
            .or_else(|| {
                info.id()
                    .strip_prefix("window:")
                    .and_then(|rest| rest.parse::<u32>().ok())
                    .map(|number| number as usize as isize)
            }),
        SourceKind::Monitor => info
            .id()
            .strip_prefix("display:hmonitor:")
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
            .map(|value| value as isize),
    };
    SourceDescriptor {
        id: info.id().to_owned(),
        title: info.title().to_owned(),
        kind,
        handle,
    }
}

/// 启用 Rune 媒体后端（首次枚举/缩略图前调用一次；幂等）。
fn ensure_media_enabled() {
    static ONCE: Once = Once::new();
    ONCE.call_once(rune::media::video::enable_playback);
}

/// 异步枚举来源；回调在后台线程被调用，空列表以 `Err` 形式回调。
pub fn list_sources_async(
    callback: impl FnOnce(Result<Vec<ScreenSourceEntry>, String>) + Send + 'static,
) {
    ensure_media_enabled();
    let options = ScreenListOptions::new().exclude_self(true);
    ScreenSource::list(options, move |list| {
        let descriptors: Vec<SourceDescriptor> =
            list.iter().map(descriptor_from_info).collect();
        let _ = callback(map_sources(descriptors));
    });
}

/// 阻塞枚举显示器与窗口来源（带超时）。
pub fn list_sources() -> Result<Vec<ScreenSourceEntry>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    list_sources_async(move |result| {
        let _ = tx.send(result);
    });
    match rx.recv_timeout(SOURCE_LIST_TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err("枚举屏幕来源超时".to_string()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("枚举屏幕来源失败".to_string()),
    }
}

fn convert_thumbnail(pixels: Option<Pixels>) -> Result<ThumbnailImage, String> {
    let pixels = pixels.ok_or_else(|| "无法加载缩略图".to_string())?;
    let (width, height) = pixels.size();
    if width == 0 || height == 0 {
        return Err("缩略图尺寸无效".to_string());
    }
    let rgba = pixels.rgba();
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "缩略图尺寸溢出".to_string())?;
    if rgba.len() != expected {
        return Err("缩略图数据长度无效".to_string());
    }
    Ok(ThumbnailImage {
        width,
        height,
        rgba,
    })
}

/// 异步加载缩略图（最长边不超过 `max_size`，上限 4096）。
pub fn load_thumbnail_async(
    source_id: String,
    max_size: u32,
    callback: impl FnOnce(Result<ThumbnailImage, String>) + Send + 'static,
) {
    if source_id.trim().is_empty() {
        let _ = callback(Err("来源 ID 为空".to_string()));
        return;
    }
    if max_size == 0 {
        let _ = callback(Err("缩略图尺寸无效".to_string()));
        return;
    }
    ensure_media_enabled();
    ScreenSource::thumbnail(&source_id, max_size, move |pixels| {
        let _ = callback(convert_thumbnail(pixels));
    });
}

/// 阻塞加载缩略图（默认 320 最长边，带超时）。
pub fn load_thumbnail(source: &ScreenSourceEntry) -> Result<ThumbnailImage, String> {
    load_thumbnail_with_size(source, DEFAULT_THUMBNAIL_SIZE)
}

/// 阻塞加载指定尺寸缩略图（带超时）。
pub fn load_thumbnail_with_size(
    source: &ScreenSourceEntry,
    max_size: u32,
) -> Result<ThumbnailImage, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    load_thumbnail_async(source.id.clone(), max_size, move |result| {
        let _ = tx.send(result);
    });
    match rx.recv_timeout(SOURCE_LIST_TIMEOUT) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err("加载缩略图超时".to_string()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("加载缩略图失败".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(id: &str, title: &str, kind: SourceKind, handle: Option<isize>) -> SourceDescriptor {
        SourceDescriptor {
            id: id.to_string(),
            title: title.to_string(),
            kind,
            handle,
        }
    }

    #[test]
    fn map_sources_maps_monitor_and_window() {
        let entries = map_sources(vec![
            descriptor("display:\\\\.\\DISPLAY1", "显示器 1", SourceKind::Monitor, None),
            descriptor("window:1234", "记事本", SourceKind::Window, Some(1234)),
        ])
        .expect("non-empty list maps");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "display:\\\\.\\DISPLAY1");
        assert_eq!(entries[0].title, "显示器 1");
        assert_eq!(entries[0].kind, SourceKind::Monitor);
        assert_eq!(entries[0].handle, None);
        assert_eq!(entries[1].id, "window:1234");
        assert_eq!(entries[1].kind, SourceKind::Window);
        assert_eq!(entries[1].handle, Some(1234));
    }

    #[test]
    fn map_sources_rejects_empty_and_blank_ids() {
        assert!(map_sources(Vec::<SourceDescriptor>::new()).is_err());
        let err = map_sources(vec![descriptor("   ", "空", SourceKind::Window, None)]);
        assert_eq!(err.unwrap_err(), "未找到可共享的显示器或窗口");
    }

    #[test]
    fn map_sources_falls_back_to_id_for_empty_title() {
        let entries = map_sources(vec![descriptor(
            "window:42",
            "  ",
            SourceKind::Window,
            Some(42),
        )])
        .expect("maps");
        assert_eq!(entries[0].title, "window:42");
    }

    #[test]
    fn thumbnail_conversion_rejects_missing() {
        assert!(convert_thumbnail(None).is_err());
    }
}
