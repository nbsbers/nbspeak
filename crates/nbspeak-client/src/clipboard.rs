//! 系统剪贴板抽象与实现。

use std::sync::{Arc, Mutex};

pub trait Clipboard: Send + Sync {
    fn copy(&self, text: &str) -> Result<(), String>;
}

#[derive(Clone, Default)]
pub struct MemoryClipboard {
    shared: Arc<Mutex<Option<String>>>,
}

impl MemoryClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shared(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.shared)
    }

    pub fn last_text(&self) -> Option<String> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Clipboard for MemoryClipboard {
    fn copy(&self, text: &str) -> Result<(), String> {
        *self.shared.lock().unwrap_or_else(|p| p.into_inner()) = Some(text.to_string());
        Ok(())
    }
}

#[cfg(windows)]
#[derive(Default)]
pub struct SystemClipboard;

#[cfg(windows)]
impl Clipboard for SystemClipboard {
    fn copy(&self, text: &str) -> Result<(), String> {
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;

        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * 2;
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return Err("打开剪贴板失败".to_string());
            }
            let result = (|| {
                if EmptyClipboard() == 0 {
                    return Err("清空剪贴板失败".to_string());
                }
                let handle = GlobalAlloc(GMEM_MOVEABLE, byte_len);
                if handle.is_null() {
                    return Err("分配剪贴板内存失败".to_string());
                }
                let ptr = GlobalLock(handle);
                if ptr.is_null() {
                    return Err("锁定剪贴板内存失败".to_string());
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
                let _ = GlobalUnlock(handle);
                if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
                    return Err("写入剪贴板失败".to_string());
                }
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        }
    }
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct SystemClipboard;

#[cfg(not(windows))]
impl Clipboard for SystemClipboard {
    fn copy(&self, _text: &str) -> Result<(), String> {
        Err("当前平台不支持系统剪贴板".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_clipboard_records_text() {
        let clipboard = MemoryClipboard::new();
        clipboard.copy("邀请码-123").unwrap();
        assert_eq!(clipboard.last_text().as_deref(), Some("邀请码-123"));
        assert_eq!(clipboard.shared().lock().unwrap().as_deref(), Some("邀请码-123"));
    }
}
