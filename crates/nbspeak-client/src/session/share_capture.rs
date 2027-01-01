//! 屏幕/系统声音采集适配层：把采集模块回调转换为会话线程可消费的通道。

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::capture::{
    self, CaptureConfig, CaptureEvent as RawCaptureEvent, ScreenSourceEntry, SourceKind,
};

/// 一帧采集到的 I420 画面（连续平面）。
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub i420: Vec<u8>,
    pub timestamp_us: i64,
}

/// 采集线程产生的视频/系统声音事件。
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    Video(CapturedFrame),
    /// 48 kHz 立体声交错 i16 系统声音。
    Audio(Vec<i16>),
}

/// 开始采集的参数。
#[derive(Debug, Clone)]
pub struct ShareCaptureOptions {
    pub source_id: String,
    pub source_title: String,
    pub is_window: bool,
    pub handle: Option<isize>,
    pub with_audio: bool,
    pub width: u32,
    pub height: u32,
}

/// 正在运行的共享采集会话。
pub struct ShareCaptureSession {
    pub events: mpsc::UnboundedReceiver<CaptureEvent>,
    system_audio_available: bool,
    stop: Option<Box<dyn FnOnce() + Send>>,
    error: Arc<Mutex<Option<String>>>,
}

impl ShareCaptureSession {
    pub fn start(options: ShareCaptureOptions) -> Result<Self, String> {
        let entry = ScreenSourceEntry {
            id: options.source_id,
            title: options.source_title,
            kind: if options.is_window {
                SourceKind::Window
            } else {
                SourceKind::Monitor
            },
            handle: options.handle,
        };
        let config = CaptureConfig {
            fps: 30,
            show_cursor: true,
            exclude_self: true,
            max_width: options.width.clamp(2, 1920),
            max_height: options.height.clamp(2, 1080),
        };
        let (tx, events) = mpsc::unbounded_channel();
        let error = Arc::new(Mutex::new(None));
        let error_for_sink = Arc::clone(&error);
        let video_tx = tx.clone();
        let screen_handle = capture::start_capture_with_events(&entry, config, move |event| {
            match event {
                RawCaptureEvent::Frame(frame) => {
                    let _ = video_tx.send(CaptureEvent::Video(CapturedFrame {
                        width: frame.width,
                        height: frame.height,
                        i420: frame.i420,
                        timestamp_us: i64::try_from(frame.timestamp_us).unwrap_or(i64::MAX),
                    }));
                }
                RawCaptureEvent::Error(message) => {
                    let mut slot = error_for_sink
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if slot.is_none() {
                        *slot = Some(if message.trim().is_empty() {
                            "共享已中断".to_string()
                        } else {
                            message
                        });
                    }
                }
                RawCaptureEvent::Stopped => {}
            }
        })?;

        let mut audio_handle = None;
        let mut system_audio_available = false;
        if options.with_audio {
            match capture::start_system_audio(move |chunk| {
                if !chunk.samples.is_empty() {
                    let _ = tx.send(CaptureEvent::Audio(chunk.samples));
                }
            }) {
                Ok(handle) => {
                    audio_handle = Some(handle);
                    system_audio_available = true;
                }
                Err(_) => {
                    // 不支持系统声音时仅降级为视频共享，不降级到整机 loopback。
                    system_audio_available = false;
                }
            }
        }

        let mut screen_handle = Some(screen_handle);
        let mut audio_handle = audio_handle;
        let stop = Box::new(move || {
            if let Some(handle) = audio_handle.take() {
                handle.stop();
            }
            if let Some(handle) = screen_handle.take() {
                handle.stop();
            }
        });
        Ok(Self {
            events,
            system_audio_available,
            stop: Some(stop),
            error,
        })
    }

    pub fn system_audio_available(&self) -> bool {
        self.system_audio_available
    }

    pub fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

impl Drop for ShareCaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_source_fails_without_starting_audio() {
        let result = ShareCaptureSession::start(ShareCaptureOptions {
            source_id: "does-not-exist".into(),
            source_title: "无效来源".into(),
            is_window: true,
            handle: None,
            with_audio: true,
            width: 1280,
            height: 720,
        });
        assert!(result.is_err());
    }

    #[test]
    fn capture_event_variants_clone() {
        let event = CaptureEvent::Video(CapturedFrame {
            width: 2,
            height: 2,
            i420: vec![0; 6],
            timestamp_us: 10,
        });
        assert!(matches!(event.clone(), CaptureEvent::Video(_)));
        let audio = CaptureEvent::Audio(vec![1, 2, 3, 4]);
        assert!(matches!(audio.clone(), CaptureEvent::Audio(samples) if samples.len() == 4));
    }
}
