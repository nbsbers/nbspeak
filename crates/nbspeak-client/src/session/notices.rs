//! 房间页警告文案（会话层与 UI 共用）。

pub const WARN_DENOISE_UNAVAILABLE: &str = "降噪不可用：已回退为原始麦克风音频";
pub const WARN_MIC_UNAVAILABLE: &str = "麦克风不可用：无法采集本机语音";
pub const WARN_OUTPUT_UNAVAILABLE: &str = "输出设备不可用：无法播放成员语音";
pub const WARN_RECONNECTING: &str = "重连中：网络连接中断，正在尝试恢复";
