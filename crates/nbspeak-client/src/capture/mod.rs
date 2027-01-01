//! 屏幕画面与系统声音采集层。
//!
//! - [`sources`]：基于 Rune `ScreenSource::list` / `thumbnail` 的来源枚举与缩略图适配。
//! - [`screen`]：Windows Graphics Capture 屏幕/窗口采集、BGRA→I420 与缩放纯函数。
//! - [`system_audio`]：Windows WASAPI 进程级排除 loopback 系统声音采集与 PCM 转换。
//! - [`queue`]：有界只保留最新帧队列。

mod lifecycle;

pub mod queue;
pub mod screen;
pub mod sources;
pub mod system_audio;

pub use queue::LatestFrameQueue;
pub use screen::{
    CaptureConfig, CaptureEvent, CaptureHandle, CapturedFrame, ScreenCaptureHandle,
    bgra_to_i420, bgra_to_i420_scaled, fit_even_dimensions, screen_capture_supported,
    start_capture, start_capture_with_events,
};
pub use sources::{
    DEFAULT_THUMBNAIL_SIZE, SOURCE_LIST_TIMEOUT, ScreenSourceEntry, SourceDescriptor, SourceKind,
    ThumbnailImage, list_sources, list_sources_async, load_thumbnail, load_thumbnail_async,
    load_thumbnail_with_size, map_sources,
};
pub use system_audio::{
    AudioCaptureHandle, PcmConverter, PcmFormat, SILENCE_FRAME, SYSTEM_AUDIO_CHANNELS,
    SYSTEM_AUDIO_FRAME_I16_LEN, SYSTEM_AUDIO_FRAME_MS, SYSTEM_AUDIO_FRAME_SAMPLES,
    SYSTEM_AUDIO_SAMPLE_RATE, SYSTEM_AUDIO_UNAVAILABLE, SampleEncoding, SystemAudioCaptureHandle,
    SystemAudioChunk, TARGET_FORMAT, build_supports_process_loopback, choose_capture_format,
    convert_to_48k_stereo_i16, negotiate_output_format, silence_frame, start_system_audio,
    system_audio_supported,
};
