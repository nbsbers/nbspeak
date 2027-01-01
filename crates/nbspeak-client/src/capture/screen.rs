//! Windows Graphics Capture 屏幕/窗口采集模块。
//!
//! - 纯函数：[`fit_even_dimensions`]、[`bgra_to_i420`]、[`bgra_to_i420_scaled`]。
//! - 采集线程：在独立 MTA 线程上创建 D3D11 设备与 `Windows.Graphics.Capture` 会话，
//!   将 BGRA 帧缩放到不超过配置上限（默认 1920×1080）的偶数尺寸并转换为 I420。
//! - 帧传递：采集线程只向容量 1 的 [`LatestFrameQueue`] 写入最新帧，sink 线程慢时丢旧帧；
//!   时间戳基于单调时钟 `Instant`，保证递增。
//! - 生命周期：停止句柄或 `Drop` 时置停止标志、唤醒 worker 并 join 采集线程与 sink 线程，
//!   关闭 WGC 会话/帧池并释放 D3D11 资源；失败或被捕获来源关闭时记录错误状态并发出事件。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::lifecycle::{CaptureLifecycle, ThreadedHandle};
use super::queue::LatestFrameQueue;
use super::sources::{ScreenSourceEntry, SourceKind};

/// 默认最大宽度。
pub const DEFAULT_MAX_WIDTH: u32 = 1920;
/// 默认最大高度。
pub const DEFAULT_MAX_HEIGHT: u32 = 1080;

/// 屏幕采集配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureConfig {
    /// 目标帧率（1..=240）。
    pub fps: u32,
    /// 是否采集鼠标指针。
    pub show_cursor: bool,
    /// 显示器采集时是否排除当前应用自身窗口。
    pub exclude_self: bool,
    /// 输出最大宽度。
    pub max_width: u32,
    /// 输出最大高度。
    pub max_height: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 30,
            show_cursor: true,
            exclude_self: true,
            max_width: DEFAULT_MAX_WIDTH,
            max_height: DEFAULT_MAX_HEIGHT,
        }
    }
}

impl CaptureConfig {
    fn validate(&self) -> Result<(), String> {
        if self.fps == 0 || self.fps > 240 {
            return Err("采集帧率必须在 1 到 240 之间".to_string());
        }
        if self.max_width == 0 || self.max_height == 0 {
            return Err("采集最大尺寸必须大于 0".to_string());
        }
        Ok(())
    }
}

/// 采集得到的一帧 I420 画面。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedFrame {
    /// 输出宽度（偶数）。
    pub width: u32,
    /// 输出高度（偶数）。
    pub height: u32,
    /// I420 平面数据：Y 平面后接 U、V 平面。
    pub i420: Vec<u8>,
    /// 单调时间戳（微秒）。
    pub timestamp_us: u64,
}

/// 采集事件（失败/来源关闭时给出错误状态）。
#[derive(Debug)]
pub enum CaptureEvent {
    /// 新的一帧画面。
    Frame(CapturedFrame),
    /// 采集失败或来源关闭。
    Error(String),
    /// 采集已停止（sink 不会再收到事件）。
    Stopped,
}

/// 屏幕采集停止句柄。
pub struct ScreenCaptureHandle {
    inner: ThreadedHandle,
    source_id: String,
}

impl ScreenCaptureHandle {
    /// 停止采集并 join 线程。可重复调用。
    pub fn stop(&self) {
        self.inner.stop();
    }

    /// 是否仍在运行。
    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    /// 最近一次错误状态。
    pub fn last_error(&self) -> Option<String> {
        self.inner.last_error()
    }

    /// 已通过 sink 交付的帧数。
    pub fn frames_delivered(&self) -> u64 {
        self.inner.counter()
    }

    /// 采集来源 ID。
    pub fn source_id(&self) -> &str {
        &self.source_id
    }
}

impl Drop for ScreenCaptureHandle {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

/// 兼容别名。
pub type CaptureHandle = ScreenCaptureHandle;

/// 把任意宽高等比缩放到不超过 `max_width × max_height`，并保证宽高为偶数。
///
/// 宽或高为 0 时返回 `(0, 0)`；否则结果至少为 2。
pub fn fit_even_dimensions(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let cap_w = (max_width.max(2)) & !1;
    let cap_h = (max_height.max(2)) & !1;
    let w = width as f64;
    let h = height as f64;
    let scale = (cap_w as f64 / w)
        .min(cap_h as f64 / h)
        .min(1.0);
    let mut out_w = ((w * scale).round() as u32).clamp(2, cap_w);
    let mut out_h = ((h * scale).round() as u32).clamp(2, cap_h);
    out_w &= !1;
    out_h &= !1;
    if out_w < 2 {
        out_w = 2;
    }
    if out_h < 2 {
        out_h = 2;
    }
    (out_w, out_h)
}

#[inline]
fn clamp_u8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

#[inline]
fn rgb_to_y(r: u8, g: u8, b: u8) -> u8 {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    clamp_u8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16)
}

#[inline]
fn rgb_to_u(r: u8, g: u8, b: u8) -> i32 {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128
}

#[inline]
fn rgb_to_v(r: u8, g: u8, b: u8) -> i32 {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128
}

fn validate_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
) -> Option<(usize, usize)> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    if stride < row_bytes {
        return None;
    }
    let last_row = usize::try_from(height - 1).ok()?;
    let needed = last_row
        .checked_mul(stride)?
        .checked_add(row_bytes)?;
    if bgra.len() < needed {
        return None;
    }
    Some((row_bytes, stride))
}

fn convert_to_i420_with<F>(
    dst_w: u32,
    dst_h: u32,
    mut sample: F,
) -> Vec<u8>
where
    F: FnMut(u32, u32) -> (u8, u8, u8),
{
    let w_even = (dst_w & !1) as usize;
    let h_even = (dst_h & !1) as usize;
    if w_even < 2 || h_even < 2 {
        return Vec::new();
    }
    let y_len = w_even * h_even;
    let chroma_len = (w_even / 2) * (h_even / 2);
    let mut out = vec![0u8; y_len + 2 * chroma_len];

    for y in 0..h_even {
        for x in 0..w_even {
            let (r, g, b) = sample(x as u32, y as u32);
            out[y * w_even + x] = rgb_to_y(r, g, b);
        }
    }
    let u_offset = y_len;
    let v_offset = y_len + chroma_len;
    let cw = w_even / 2;
    for cy in 0..(h_even / 2) {
        for cx in 0..cw {
            let x0 = (cx * 2) as u32;
            let y0 = (cy * 2) as u32;
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let (r, g, b) = sample(x0 + dx, y0 + dy);
                    r_sum += i32::from(r);
                    g_sum += i32::from(g);
                    b_sum += i32::from(b);
                }
            }
            let r = (r_sum / 4) as u8;
            let g = (g_sum / 4) as u8;
            let b = (b_sum / 4) as u8;
            let idx = cy * cw + cx;
            out[u_offset + idx] = clamp_u8(rgb_to_u(r, g, b));
            out[v_offset + idx] = clamp_u8(rgb_to_v(r, g, b));
        }
    }
    out
}

/// 把 top-down BGRA 图像转换为 I420；奇数宽高会向下偶数化（裁剪最后一行/列）。
///
/// `stride` 为每行字节数（至少 `width * 4`）。输入无效时返回空 `Vec`。
pub fn bgra_to_i420(bgra: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let Some((row_bytes, stride)) = validate_bgra(bgra, width, height, stride) else {
        return Vec::new();
    };
    let w_even = width & !1;
    let h_even = height & !1;
    if w_even < 2 || h_even < 2 || row_bytes < (w_even as usize) * 4 {
        return Vec::new();
    }
    convert_to_i420_with(w_even, h_even, |x, y| {
        let offset = y as usize * stride + x as usize * 4;
        (bgra[offset + 2], bgra[offset + 1], bgra[offset])
    })
}

/// 把 top-down BGRA 图像最近邻缩放到 `dst_w × dst_h` 后转换为 I420（输出尺寸向下偶数化）。
/// 使用 libwebrtc 内置的 libyuv 快速把 BGRA 转为 I420（BT.601 limited range）。
/// 输入尺寸必须为偶数且 stride 足以覆盖一行；否则回退到纯 Rust 路径。
pub fn bgra_to_i420_fast(bgra: &[u8], width: u32, height: u32, stride: usize) -> Vec<u8> {
    let Some((_, stride)) = validate_bgra(bgra, width, height, stride) else {
        return Vec::new();
    };
    let w_even = width & !1;
    let h_even = height & !1;
    if w_even < 2 || h_even < 2 || w_even != width || h_even != height {
        return bgra_to_i420(bgra, width, height, stride);
    }
    let Ok(stride_u32) = u32::try_from(stride) else {
        return bgra_to_i420(bgra, width, height, stride);
    };
    let w = w_even as usize;
    let h = h_even as usize;
    let cw = w / 2;
    let ch = h / 2;
    let y_len = w * h;
    let c_len = cw * ch;
    let mut out = vec![0u8; y_len + 2 * c_len];
    let (y_plane, chroma) = out.split_at_mut(y_len);
    let (u_plane, v_plane) = chroma.split_at_mut(c_len);
    livekit::webrtc::native::yuv_helper::argb_to_i420(
        bgra,
        stride_u32,
        y_plane,
        w_even,
        u_plane,
        cw as u32,
        v_plane,
        cw as u32,
        w_even as i32,
        h_even as i32,
    );
    out
}

pub fn bgra_to_i420_scaled(
    bgra: &[u8],
    src_width: u32,
    src_height: u32,
    stride: usize,
    dst_width: u32,
    dst_height: u32,
) -> Vec<u8> {
    let Some((_row_bytes, stride)) = validate_bgra(bgra, src_width, src_height, stride) else {
        return Vec::new();
    };
    if dst_width < 2 || dst_height < 2 {
        return Vec::new();
    }
    let dw = (dst_width & !1) as usize;
    let dh = (dst_height & !1) as usize;
    let sw = src_width as usize;
    let sh = src_height as usize;
    convert_to_i420_with(dw as u32, dh as u32, |x, y| {
        let sx = ((x as usize * sw) / dw).min(sw - 1);
        let sy = ((y as usize * sh) / dh).min(sh - 1);
        let offset = sy * stride + sx * 4;
        (bgra[offset + 2], bgra[offset + 1], bgra[offset])
    })
}

struct FrameMailbox {
    state: Mutex<MailboxState>,
    condvar: Condvar,
}

struct MailboxState {
    queue: LatestFrameQueue<CapturedFrame>,
    closed: bool,
}

impl FrameMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                queue: LatestFrameQueue::new(1),
                closed: false,
            }),
            condvar: Condvar::new(),
        }
    }

    fn push(&self, frame: CapturedFrame) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.push(frame);
        drop(state);
        self.condvar.notify_one();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        self.condvar.notify_all();
    }

    fn pop_wait(&self, stop: &AtomicBool, timeout: Duration) -> Option<CapturedFrame> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(frame) = state.queue.pop_latest() {
                return Some(frame);
            }
            if state.closed || stop.load(Ordering::Acquire) {
                return None;
            }
            let (guard, _) = self
                .condvar
                .wait_timeout(state, timeout)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    fn is_empty(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .is_empty()
    }
}

fn sink_worker(
    mailbox: Arc<FrameMailbox>,
    lifecycle: Arc<CaptureLifecycle>,
    mut sink: Box<dyn FnMut(CaptureEvent) + Send>,
) {
    let stop = lifecycle.stop_flag();
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        match mailbox.pop_wait(&stop, Duration::from_millis(20)) {
            Some(frame) => {
                lifecycle.inc_counter(1);
                sink(CaptureEvent::Frame(frame));
            }
            None => {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if mailbox.is_closed() && mailbox.is_empty() {
                    if let Some(error) = lifecycle.error() {
                        sink(CaptureEvent::Error(error));
                    }
                    sink(CaptureEvent::Stopped);
                    break;
                }
            }
        }
    }
}

fn capture_worker(
    source: ScreenSourceEntry,
    config: CaptureConfig,
    mailbox: Arc<FrameMailbox>,
    lifecycle: Arc<CaptureLifecycle>,
    setup_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    let setup = imp::CaptureSession::start(&source, &config, &lifecycle);
    let session = match setup {
        Ok(session) => session,
        Err(error) => {
            let _ = setup_tx.send(Err(error));
            mailbox.close();
            return;
        }
    };
    if setup_tx.send(Ok(())).is_err() {
        mailbox.close();
        return;
    }
    let result = session.run(&config, &mailbox, &lifecycle);
    if let Err(error) = result {
        lifecycle.set_error(error);
    }
    mailbox.close();
}

fn start_capture_events(
    source: &ScreenSourceEntry,
    config: CaptureConfig,
    sink: Box<dyn FnMut(CaptureEvent) + Send>,
) -> Result<ScreenCaptureHandle, String> {
    config.validate()?;
    if source.id.trim().is_empty() {
        return Err("来源 ID 为空".to_string());
    }
    imp::validate_source(source)?;
    let lifecycle = CaptureLifecycle::new();
    let mailbox = Arc::new(FrameMailbox::new());
    let (setup_tx, setup_rx) = std::sync::mpsc::sync_channel(1);

    let capture_lifecycle = Arc::clone(&lifecycle);
    let capture_mailbox = Arc::clone(&mailbox);
    let capture_source = source.clone();
    let capture_handle = thread::Builder::new()
        .name("nbspeak-screen-capture".into())
        .spawn(move || {
            capture_worker(
                capture_source,
                config,
                capture_mailbox,
                capture_lifecycle,
                setup_tx,
            );
        })
        .map_err(|err| format!("启动屏幕采集线程失败: {err}"))?;
    lifecycle.register_thread(capture_handle);

    let sink_handle = thread::Builder::new()
        .name("nbspeak-screen-sink".into())
        .spawn({
            let lifecycle = Arc::clone(&lifecycle);
            let mailbox = Arc::clone(&mailbox);
            move || sink_worker(mailbox, lifecycle, sink)
        })
        .map_err(|err| format!("启动屏幕帧分发线程失败: {err}"))?;
    lifecycle.register_thread(sink_handle);

    match setup_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(ScreenCaptureHandle {
            inner: ThreadedHandle::new(lifecycle),
            source_id: source.id.clone(),
        }),
        Ok(Err(error)) => {
            lifecycle.stop();
            Err(error)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            lifecycle.stop();
            Err("启动 Windows Graphics Capture 超时".to_string())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            lifecycle.stop();
            Err("屏幕采集线程提前退出".to_string())
        }
    }
}

/// 启动屏幕/窗口采集，帧通过回调交付；错误状态通过句柄 [`ScreenCaptureHandle::last_error`] 获取。
pub fn start_capture(
    source: &ScreenSourceEntry,
    config: CaptureConfig,
    sink: impl FnMut(CapturedFrame) + Send + 'static,
) -> Result<ScreenCaptureHandle, String> {
    let mut sink = Some(sink);
    start_capture_events(
        source,
        config,
        Box::new(move |event| {
            if let CaptureEvent::Frame(frame) = event
                && let Some(callback) = sink.as_mut()
            {
                callback(frame);
            }
        }),
    )
}

/// 启动屏幕/窗口采集并同时交付帧、错误与停止事件。
pub fn start_capture_with_events(
    source: &ScreenSourceEntry,
    config: CaptureConfig,
    sink: impl FnMut(CaptureEvent) + Send + 'static,
) -> Result<ScreenCaptureHandle, String> {
    start_capture_events(source, config, Box::new(sink))
}

/// 平均帧率限制器：按到达间隔累计时间，避免 60Hz/高刷源固定丢帧导致实际帧率低于目标。
struct FrameRateGate {
    interval: Duration,
    accum: Duration,
    last: Option<Instant>,
}

impl FrameRateGate {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            accum: Duration::ZERO,
            last: None,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let Some(last) = self.last else {
            self.last = Some(now);
            return true;
        };
        let delta = now.duration_since(last).min(self.interval);
        self.last = Some(now);
        self.accum = (self.accum + delta).min(self.interval.saturating_mul(2));
        if self.accum >= self.interval {
            self.accum = self.accum.saturating_sub(self.interval);
            true
        } else {
            false
        }
    }
}

/// 当前系统是否支持 Windows Graphics Capture。
pub fn screen_capture_supported() -> bool {
    imp::supported()
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) fn supported() -> bool {
        false
    }

    pub(super) fn validate_source(_source: &ScreenSourceEntry) -> Result<(), String> {
        Err("Windows Graphics Capture 仅在 Windows 上可用".to_string())
    }

    pub(super) struct CaptureSession;

    impl CaptureSession {
        pub(super) fn start(
            _source: &ScreenSourceEntry,
            _config: &CaptureConfig,
            _lifecycle: &CaptureLifecycle,
        ) -> Result<Self, String> {
            Err("Windows Graphics Capture 仅在 Windows 上可用".to_string())
        }

        pub(super) fn run(
            self,
            _config: &CaptureConfig,
            _mailbox: &FrameMailbox,
            _lifecycle: &CaptureLifecycle,
        ) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use windows::core::{
        GUID, HRESULT, HSTRING, IInspectable, IUnknown, Interface,
    };
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::{SizeInt32};
    use windows::Win32::Foundation::{
        BOOL, HMODULE, HWND, LPARAM, RECT,
    };
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{
        RoGetActivationFactory, RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowDisplayAffinity, GetWindowThreadProcessId, IsWindow,
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
    };

    const FRAME_POOL_BUFFERS: i32 = 2;

    /// 自定义 `IDirect3DDxgiInterfaceAccess`（windows 0.54 未生成该 interop 接口）。
    #[repr(transparent)]
    #[derive(Clone)]
    struct IDirect3DDxgiInterfaceAccess(IUnknown);

    #[repr(C)]
    #[allow(non_snake_case)]
    struct IDirect3DDxgiInterfaceAccessVtbl {
        base__: windows::core::IUnknown_Vtbl,
        GetInterface: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT,
    }

    unsafe impl Interface for IDirect3DDxgiInterfaceAccess {
        type Vtable = IDirect3DDxgiInterfaceAccessVtbl;
        const IID: GUID = GUID::from_u128(0xa9b3d012_3df2_4ee3_b8d1_8695f457d3c1);
    }

    struct RoInit {
        initialized: bool,
    }

    impl RoInit {
        fn mta() -> Result<Self, String> {
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => Ok(Self { initialized: true }),
                Err(err) if err.code() == HRESULT(0x8001_0106_u32 as i32) => {
                    Ok(Self { initialized: false })
                }
                Err(err) => Err(format!("初始化 Windows Runtime 失败: {err}")),
            }
        }
    }

    impl Drop for RoInit {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { RoUninitialize() };
            }
        }
    }

    /// 显示器采集时临时对当前进程窗口设置 `WDA_EXCLUDEFROMCAPTURE`，停止时恢复。
    struct DisplayAffinityGuard {
        saved: Vec<(HWND, u32)>,
    }

    impl DisplayAffinityGuard {
        fn apply() -> Self {
            let mut windows = Vec::new();
            let mut context = WindowEnumContext {
                pid: unsafe { GetCurrentProcessId() },
                out: &mut windows,
            };
            let _ = unsafe {
                EnumWindows(
                    Some(enum_own_windows),
                    LPARAM((&raw mut context) as isize),
                )
            };
            let mut saved = Vec::new();
            for hwnd in windows {
                let mut previous = 0u32;
                if unsafe { GetWindowDisplayAffinity(hwnd, &mut previous) }.is_ok()
                    && unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_ok()
                {
                    saved.push((hwnd, previous));
                }
            }
            Self { saved }
        }
    }

    impl Drop for DisplayAffinityGuard {
        fn drop(&mut self) {
            for (hwnd, previous) in self.saved.drain(..) {
                use windows::Win32::UI::WindowsAndMessaging::WINDOW_DISPLAY_AFFINITY;
                let _ = unsafe {
                    SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(previous))
                };
            }
        }
    }

    struct WindowEnumContext<'a> {
        pid: u32,
        out: &'a mut Vec<HWND>,
    }

    unsafe extern "system" fn enum_own_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let context = unsafe { &mut *(lparam.0 as *mut WindowEnumContext<'_>) };
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid == context.pid {
            context.out.push(hwnd);
        }
        BOOL(1)
    }

    struct MonitorEnumContext<'a> {
        target: &'a str,
        found: Option<HMONITOR>,
    }

    unsafe extern "system" fn enum_monitor(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let context = unsafe { &mut *(lparam.0 as *mut MonitorEnumContext<'_>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let ok = unsafe {
            GetMonitorInfoW(
                hmonitor,
                (&raw mut info).cast::<MONITORINFO>(),
            )
        };
        if ok.0 != 0 {
            let len = info
                .szDevice
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..len]);
            if name.eq_ignore_ascii_case(context.target) {
                context.found = Some(hmonitor);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    fn resolve_monitor(source: &ScreenSourceEntry) -> Result<HMONITOR, String> {
        if let Some(rest) = source.id.strip_prefix("display:hmonitor:")
            && let Ok(value) = usize::from_str_radix(rest.trim(), 16)
        {
            let monitor = HMONITOR(value as isize);
            if !monitor.is_invalid() {
                return Ok(monitor);
            }
        }
        if let Some(handle) = source.handle {
            let monitor = HMONITOR(handle);
            if !monitor.is_invalid() {
                return Ok(monitor);
            }
        }
        let device = source
            .id
            .strip_prefix("display:")
            .unwrap_or(source.id.as_str());
        if !device.is_empty() {
            let mut context = MonitorEnumContext {
                target: device,
                found: None,
            };
            let _ = unsafe {
                EnumDisplayMonitors(
                    HDC::default(),
                    None,
                    Some(enum_monitor),
                    LPARAM((&raw mut context) as isize),
                )
            };
            if let Some(monitor) = context.found {
                return Ok(monitor);
            }
        }
        Err(format!("未找到显示器来源: {}", source.id))
    }

    fn resolve_window(source: &ScreenSourceEntry) -> Result<HWND, String> {
        let raw = source
            .handle
            .map(|value| value as usize)
            .or_else(|| {
                source
                    .id
                    .strip_prefix("window:")
                    .and_then(|rest| rest.trim().parse::<usize>().ok())
            })
            .ok_or_else(|| format!("无效的窗口来源: {}", source.id))?;
        if raw == 0 {
            return Err(format!("无效的窗口来源: {}", source.id));
        }
        let hwnd = HWND(raw as isize);
        if unsafe { IsWindow(hwnd) }.0 == 0 {
            return Err("目标窗口不存在或已关闭".to_string());
        }
        Ok(hwnd)
    }

    fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut last_error = String::new();
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let result = unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            match result {
                Ok(()) => {
                    if let (Some(device), Some(context)) = (device, context) {
                        return Ok((device, context));
                    }
                }
                Err(err) => last_error = err.to_string(),
            }
        }
        Err(format!("创建 D3D11 设备失败: {last_error}"))
    }

    struct MapGuard<'a> {
        context: &'a ID3D11DeviceContext,
        texture: &'a ID3D11Texture2D,
    }

    impl Drop for MapGuard<'_> {
        fn drop(&mut self) {
            unsafe { self.context.Unmap(self.texture, 0) };
        }
    }

    pub(super) struct CaptureSession {
        item: GraphicsCaptureItem,
        frame_pool: Direct3D11CaptureFramePool,
        session: GraphicsCaptureSession,
        d3d_device: IDirect3DDevice,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        pool_size: SizeInt32,
        staging: Option<(ID3D11Texture2D, u32, u32)>,
        frame_token: windows::Foundation::EventRegistrationToken,
        closed_token: windows::Foundation::EventRegistrationToken,
        #[allow(dead_code)]
        frame_handler: windows::Foundation::TypedEventHandler<
            Direct3D11CaptureFramePool,
            IInspectable,
        >,
        #[allow(dead_code)]
        closed_handler: windows::Foundation::TypedEventHandler<
            GraphicsCaptureItem,
            IInspectable,
        >,
        item_closed: Arc<AtomicBool>,
        #[allow(dead_code)]
        ro: RoInit,
        #[allow(dead_code)]
        affinity: Option<DisplayAffinityGuard>,
    }

    impl CaptureSession {
        pub(super) fn start(
            source: &ScreenSourceEntry,
            config: &CaptureConfig,
            lifecycle: &CaptureLifecycle,
        ) -> Result<Self, String> {
            let ro = RoInit::mta()?;
            let supported = GraphicsCaptureSession::IsSupported()
                .map_err(|err| format!("查询 Windows Graphics Capture 支持失败: {err}"))?;
            if !supported {
                return Err("当前系统不支持 Windows Graphics Capture".to_string());
            }
            let (device, context) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|err| format!("获取 DXGI 设备失败: {err}"))?;
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
                .map_err(|err| format!("创建 WinRT Direct3D11 设备失败: {err}"))?;
            let d3d_device: IDirect3DDevice = inspectable
                .cast()
                .map_err(|err| format!("转换 WinRT Direct3D11 设备失败: {err}"))?;

            let interop: IGraphicsCaptureItemInterop = unsafe {
                RoGetActivationFactory(&HSTRING::from(
                    "Windows.Graphics.Capture.GraphicsCaptureItem",
                ))
            }
            .map_err(|err| format!("获取 GraphicsCaptureItem 激活工厂失败: {err}"))?;

            let affinity = if source.kind == SourceKind::Monitor && config.exclude_self {
                Some(DisplayAffinityGuard::apply())
            } else {
                None
            };
            let item: GraphicsCaptureItem = match source.kind {
                SourceKind::Monitor => {
                    let monitor = resolve_monitor(source)?;
                    unsafe {
                        interop.CreateForMonitor::<HMONITOR, GraphicsCaptureItem>(monitor)
                    }
                }
                SourceKind::Window => {
                    let hwnd = resolve_window(source)?;
                    unsafe {
                        interop.CreateForWindow::<HWND, GraphicsCaptureItem>(hwnd)
                    }
                }
            }
            .map_err(|err| format!("创建 GraphicsCaptureItem 失败: {err}"))?;

            let raw_size = item
                .Size()
                .map_err(|err| format!("读取采集来源尺寸失败: {err}"))?;
            if raw_size.Width <= 0 || raw_size.Height <= 0 {
                return Err("采集来源尺寸为 0（窗口可能已最小化）".to_string());
            }
            let (pool_w, pool_h) = fit_even_dimensions(
                raw_size.Width as u32,
                raw_size.Height as u32,
                config.max_width,
                config.max_height,
            );
            let pool_size = SizeInt32 {
                Width: pool_w as i32,
                Height: pool_h as i32,
            };
            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                FRAME_POOL_BUFFERS,
                pool_size,
            )
            .map_err(|err| format!("创建采集帧池失败: {err}"))?;

            let waker = lifecycle.waker();
            let frame_handler = windows::Foundation::TypedEventHandler::<
                Direct3D11CaptureFramePool,
                IInspectable,
            >::new(move |_sender, _args| {
                waker.notify_all();
                Ok(())
            });
            let item_closed = Arc::new(AtomicBool::new(false));
            let closed_flag = Arc::clone(&item_closed);
            let closed_waker = lifecycle.waker();
            let closed_handler = windows::Foundation::TypedEventHandler::<
                GraphicsCaptureItem,
                IInspectable,
            >::new(move |_sender, _args| {
                closed_flag.store(true, Ordering::Release);
                closed_waker.notify_all();
                Ok(())
            });

            let frame_token = frame_pool
                .FrameArrived(&frame_handler)
                .map_err(|err| format!("订阅 FrameArrived 失败: {err}"))?;
            let closed_token = match item.Closed(&closed_handler) {
                Ok(token) => token,
                Err(err) => {
                    let _ = frame_pool.RemoveFrameArrived(frame_token);
                    return Err(format!("订阅来源 Closed 失败: {err}"));
                }
            };

            let session = match frame_pool.CreateCaptureSession(&item) {
                Ok(session) => session,
                Err(err) => {
                    let _ = frame_pool.RemoveFrameArrived(frame_token);
                    let _ = item.RemoveClosed(closed_token);
                    return Err(format!("创建采集会话失败: {err}"));
                }
            };
            // 游标采集是 Win10 2004+ 的能力，旧系统忽略设置失败。
            let _ = session.SetIsCursorCaptureEnabled(config.show_cursor);
            if let Err(err) = session.StartCapture() {
                let _ = frame_pool.RemoveFrameArrived(frame_token);
                let _ = item.RemoveClosed(closed_token);
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err(format!("启动 Windows Graphics Capture 失败: {err}"));
            }

            Ok(Self {
                item,
                frame_pool,
                session,
                d3d_device,
                device,
                context,
                pool_size,
                staging: None,
                frame_token,
                closed_token,
                frame_handler,
                closed_handler,
                item_closed,
                ro,
                affinity,
            })
        }

        fn read_frame_bgra(
            &mut self,
            frame: &Direct3D11CaptureFrame,
        ) -> Result<(Vec<u8>, u32, u32), String> {
            let surface = frame
                .Surface()
                .map_err(|err| format!("读取采集帧表面失败: {err}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|err| format!("获取 DXGI 接口访问失败: {err}"))?;
            let mut raw_texture: *mut c_void = ptr::null_mut();
            let hr = unsafe {
                (Interface::vtable(&access).GetInterface)(
                    Interface::as_raw(&access),
                    &<ID3D11Texture2D as Interface>::IID,
                    &mut raw_texture,
                )
            };
            if hr.is_err() || raw_texture.is_null() {
                return Err(format!("获取采集 D3D11 纹理失败: {hr:?}"));
            }
            let texture = unsafe { ID3D11Texture2D::from_raw(raw_texture) };
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err("不支持的采集像素格式".to_string());
            }
            let width = desc.Width & !1;
            let height = desc.Height & !1;
            if width < 2 || height < 2 {
                return Err("采集帧尺寸无效".to_string());
            }

            let needs_new_staging = !matches!(
                &self.staging,
                Some((_, w, h)) if *w == width && *h == height
            );
            if needs_new_staging {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut created: Option<ID3D11Texture2D> = None;
                unsafe {
                    self.device.CreateTexture2D(
                        &staging_desc,
                        None,
                        Some(&mut created),
                    )
                }
                .map_err(|err| format!("创建 D3D11 staging 纹理失败: {err}"))?;
                let created = created.ok_or_else(|| "创建 staging 纹理返回空".to_string())?;
                self.staging = Some((created, width, height));
            }
            let staging = self
                .staging
                .as_ref()
                .map(|(texture, _, _)| texture)
                .ok_or_else(|| "staging 纹理缺失".to_string())?;
            let src_box = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            unsafe {
                self.context.CopySubresourceRegion(
                    staging,
                    0,
                    0,
                    0,
                    0,
                    &texture,
                    0,
                    Some(&src_box),
                );
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.context.Map(
                    staging,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut mapped),
                )
            }
            .map_err(|err| format!("映射 staging 纹理失败: {err}"))?;
            let _map_guard = MapGuard {
                context: &self.context,
                texture: staging,
            };
            let pitch = mapped.RowPitch as usize;
            let row_bytes = width as usize * 4;
            let height_usize = height as usize;
            let total = row_bytes
                .checked_mul(height_usize)
                .ok_or_else(|| "采集帧尺寸溢出".to_string())?;
            if mapped.pData.is_null() || pitch < row_bytes {
                return Err("采集 staging 纹理映射无效".to_string());
            }
            let mut bgra = Vec::with_capacity(total);
            let base = mapped.pData.cast::<u8>().cast_const();
            for row in 0..height_usize {
                let offset = row
                    .checked_mul(pitch)
                    .ok_or_else(|| "采集行偏移溢出".to_string())?;
                let slice = unsafe {
                    std::slice::from_raw_parts(base.add(offset), row_bytes)
                };
                bgra.extend_from_slice(slice);
            }
            Ok((bgra, width, height))
        }

        pub(super) fn run(
            mut self,
            config: &CaptureConfig,
            mailbox: &FrameMailbox,
            lifecycle: &CaptureLifecycle,
        ) -> Result<(), String> {
            let interval = Duration::from_secs_f64(1.0 / f64::from(config.fps.max(1)));
            let mut gate = FrameRateGate::new(interval);
            let waker = lifecycle.waker();
            let start = Instant::now();

            while !lifecycle.stop_requested() {
                if self.item_closed.load(Ordering::Acquire) {
                    return Err("被捕获的窗口或显示器已关闭".to_string());
                }
                let mut latest_frame: Option<Direct3D11CaptureFrame> = None;
                loop {
                    match self.frame_pool.TryGetNextFrame() {
                        Ok(frame) => latest_frame = Some(frame),
                        Err(err) if err.code().0 == 0 => break,
                        Err(err) => return Err(format!("读取采集帧失败: {err}")),
                    }
                }
                if self.item_closed.load(Ordering::Acquire) {
                    return Err("被捕获的窗口或显示器已关闭".to_string());
                }
                if let Some(frame) = latest_frame {
                    if gate.allow(Instant::now()) {
                        let content = frame
                            .ContentSize()
                            .map_err(|err| format!("读取帧内容尺寸失败: {err}"))?;
                        if content.Width > 0 && content.Height > 0 {
                            let width = content.Width as u32;
                            let height = content.Height as u32;
                            let (want_w, want_h) = fit_even_dimensions(
                                width,
                                height,
                                config.max_width,
                                config.max_height,
                            );
                            if want_w != self.pool_size.Width as u32
                                || want_h != self.pool_size.Height as u32
                            {
                                let new_pool_size = SizeInt32 {
                                    Width: want_w as i32,
                                    Height: want_h as i32,
                                };
                                self.frame_pool
                                    .Recreate(
                                        &self.d3d_device,
                                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                                        FRAME_POOL_BUFFERS,
                                        new_pool_size,
                                    )
                                    .map_err(|err| format!("重建采集帧池失败: {err}"))?;
                                self.pool_size = new_pool_size;
                                drop(frame);
                                continue;
                            }
                            let (bgra, actual_w, actual_h) = self.read_frame_bgra(&frame)?;
                            drop(frame);
                            let (dst_w, dst_h) = fit_even_dimensions(
                                actual_w,
                                actual_h,
                                config.max_width,
                                config.max_height,
                            );
                            let stride = actual_w as usize * 4;
                            let i420 = if dst_w == actual_w
                                && dst_h == actual_h
                                && actual_w % 2 == 0
                                && actual_h % 2 == 0
                            {
                                bgra_to_i420_fast(&bgra, actual_w, actual_h, stride)
                            } else {
                                bgra_to_i420_scaled(
                                    &bgra, actual_w, actual_h, stride, dst_w, dst_h,
                                )
                            };
                            if !i420.is_empty() {
                                let timestamp_us =
                                    start.elapsed().as_micros().min(u64::MAX as u128) as u64;
                                mailbox.push(CapturedFrame {
                                    width: dst_w,
                                    height: dst_h,
                                    i420,
                                    timestamp_us,
                                });
                            }
                        } else {
                            drop(frame);
                        }
                    } else {
                        drop(frame);
                    }
                }
                waker.wait_timeout(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    impl Drop for CaptureSession {
        fn drop(&mut self) {
            let _ = self.frame_pool.RemoveFrameArrived(self.frame_token);
            let _ = self.item.RemoveClosed(self.closed_token);
            let _ = self.session.Close();
            let _ = self.frame_pool.Close();
            let _ = self.d3d_device.Close();
        }
    }

    pub(super) fn validate_source(source: &ScreenSourceEntry) -> Result<(), String> {
        match source.kind {
            SourceKind::Monitor => {
                resolve_monitor(source)?;
                Ok(())
            }
            SourceKind::Window => {
                resolve_window(source)?;
                Ok(())
            }
        }
    }

    pub(super) fn supported() -> bool {
        match RoInit::mta() {
            Ok(ro) => {
                let supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
                drop(ro);
                supported
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_bgra(width: u32, height: u32, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            data.extend_from_slice(&[b, g, r, 255]);
        }
        data
    }

    #[test]
    fn fit_even_dimensions_downscales_to_1080p_keeping_aspect() {
        assert_eq!(fit_even_dimensions(2560, 1440, 1920, 1080), (1920, 1080));
        assert_eq!(fit_even_dimensions(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit_even_dimensions(1920, 1080, 1920, 1080), (1920, 1080));
        assert_eq!(fit_even_dimensions(1280, 720, 1920, 1080), (1280, 720));
        assert_eq!(fit_even_dimensions(0, 720, 1920, 1080), (0, 0));
    }

    #[test]
    fn fit_even_dimensions_rounds_odd_sizes() {
        let (w, h) = fit_even_dimensions(1001, 777, 1920, 1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w <= 1920 && h <= 1080);
        assert!(w >= 2 && h >= 2);

        let (w, h) = fit_even_dimensions(3841, 2161, 1920, 1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w <= 1920 && h <= 1080);
    }

    #[test]
    fn bgra_to_i420_solid_white_pixels() {
        let bgra = solid_bgra(2, 2, 255, 255, 255);
        let i420 = bgra_to_i420(&bgra, 2, 2, 8);
        assert_eq!(i420.len(), 6);
        assert_eq!(&i420[0..4], &[235, 235, 235, 235]);
        assert_eq!(i420[4], 128);
        assert_eq!(i420[5], 128);
    }

    #[test]
    fn bgra_to_i420_solid_black_and_red() {
        let black = bgra_to_i420(&solid_bgra(2, 2, 0, 0, 0), 2, 2, 8);
        assert_eq!(&black[0..4], &[16, 16, 16, 16]);
        assert_eq!(&black[4..6], &[128, 128]);

        let red = bgra_to_i420(&solid_bgra(2, 2, 0, 0, 255), 2, 2, 8);
        assert_eq!(red[0], 82);
        assert_eq!(red[4], 90);
        assert_eq!(red[5], 240);
    }

    #[test]
    fn bgra_to_i420_handles_odd_dimensions_even_output() {
        let bgra = solid_bgra(3, 3, 255, 255, 255);
        let i420 = bgra_to_i420(&bgra, 3, 3, 12);
        // 3x3 向下偶数化为 2x2：4 个 Y + 1 个 U + 1 个 V
        assert_eq!(i420.len(), 6);
        assert_eq!(&i420[0..4], &[235, 235, 235, 235]);
    }

    #[test]
    fn bgra_to_i420_respects_stride_padding() {
        let stride = 12usize;
        let mut data = vec![0u8; stride * 2];
        // 2x2 左列红色、右列蓝色
        for y in 0..2 {
            let row = y * stride;
            data[row..row + 4].copy_from_slice(&[0, 0, 255, 255]);
            data[row + 4..row + 8].copy_from_slice(&[255, 0, 0, 255]);
        }
        let i420 = bgra_to_i420(&data, 2, 2, stride);
        assert_eq!(i420.len(), 6);
        assert_eq!(i420[0], 82);
        assert_eq!(i420[1], 41);
    }

    #[test]
    fn bgra_to_i420_rejects_short_buffers() {
        assert!(bgra_to_i420(&[], 2, 2, 8).is_empty());
        assert!(bgra_to_i420(&[0u8; 7], 2, 2, 8).is_empty());
        assert!(bgra_to_i420(&[0u8; 16], 2, 2, 4).is_empty());
    }

    #[test]
    fn scaled_conversion_outputs_even_target_size() {
        let src = solid_bgra(4, 4, 255, 255, 255);
        let i420 = bgra_to_i420_scaled(&src, 4, 4, 16, 2, 2);
        assert_eq!(i420.len(), 6);
        assert_eq!(i420[0], 235);
        let bigger = bgra_to_i420_scaled(&src, 4, 4, 16, 8, 8);
        assert_eq!(bigger.len(), 8 * 8 + 2 * 4 * 4);
    }

    #[test]
    fn frame_rate_gate_targets_thirty_fps_for_common_refresh_rates() {
        // 3 秒 60Hz 输入 → 约 90 帧
        let interval = Duration::from_secs_f64(1.0 / 30.0);
        let t0 = Instant::now();
        let mut gate = FrameRateGate::new(interval);
        let mut accepted = 0;
        for i in 0..180 {
            if gate.allow(t0 + Duration::from_micros(i * 16_667)) {
                accepted += 1;
            }
        }
        assert!((accepted as i64 - 90).abs() <= 5, "60Hz accepted={accepted}");

        // 3 秒约 52.6Hz 输入（2x 1920x1080 采集实测）→ 约 90 帧
        let mut gate = FrameRateGate::new(interval);
        let mut accepted = 0;
        for i in 0..158 {
            if gate.allow(t0 + Duration::from_micros(i * 19_000)) {
                accepted += 1;
            }
        }
        assert!((accepted as i64 - 90).abs() <= 5, "52.6Hz accepted={accepted}");

        // 3 秒 144Hz 输入 → 约 90 帧
        let mut gate = FrameRateGate::new(interval);
        let mut accepted = 0;
        for i in 0..432 {
            if gate.allow(t0 + Duration::from_micros(i * 6_944)) {
                accepted += 1;
            }
        }
        assert!((accepted as i64 - 90).abs() <= 5, "144Hz accepted={accepted}");
    }

    #[test]
    fn fast_bgra_to_i420_matches_reference_conversion() {
        let bgra = solid_bgra(4, 4, 120, 20, 50);
        let reference = bgra_to_i420(&bgra, 4, 4, 16);
        let fast = bgra_to_i420_fast(&bgra, 4, 4, 16);
        assert_eq!(fast.len(), reference.len());
        for (a, b) in fast.iter().zip(reference.iter()) {
            assert!((*a as i32 - *b as i32).abs() <= 2, "fast={} ref={}", a, b);
        }
    }

    #[test]
    fn start_capture_validates_config_and_source_without_hardware() {
        let invalid_config = CaptureConfig {
            fps: 0,
            ..CaptureConfig::default()
        };
        let source = ScreenSourceEntry {
            id: "window:0".to_string(),
            title: "missing".to_string(),
            kind: SourceKind::Window,
            handle: Some(0),
        };
        assert!(start_capture(&source, invalid_config, |_| {}).is_err());
        let empty_source = ScreenSourceEntry {
            id: "  ".to_string(),
            title: String::new(),
            kind: SourceKind::Window,
            handle: None,
        };
        assert!(start_capture(&empty_source, CaptureConfig::default(), |_| {}).is_err());
        // 不存在的窗口来源必须在启动采集线程前失败（不依赖真实硬件）。
        let missing = match start_capture(&source, CaptureConfig::default(), |_| {}) {
            Ok(handle) => {
                handle.stop();
                panic!("不存在的窗口来源不应启动成功");
            }
            Err(error) => error,
        };
        assert!(!missing.is_empty());
    }
}
