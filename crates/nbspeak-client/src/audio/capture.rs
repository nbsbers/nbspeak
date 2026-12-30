//! cpal 采集回调适配：默认输入设备、默认配置共享模式流与有界同步通道。
//!
//! 回调线程只做格式归一化（多声道算术平均下混为单声道 f32）与
//! `SyncSender::try_send`（容量 [`CAPTURE_CHANNEL_CAPACITY`] = 8 块）；通道满或
//! 接收端已关闭时丢弃该块并累加丢弃计数。回调不分配大缓冲、不加锁等待、不调用
//! 模型、不等待 Tokio。返回的 [`CaptureHandle`] 持有 cpal `Stream` 保活，必须由
//! 会话线程保存到离开/断开后再停止并丢弃。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

/// 采集回调到处理线程的同步通道容量（块数）。
pub const CAPTURE_CHANNEL_CAPACITY: usize = 8;

/// 默认输入设备采集启动错误（用户可见可读消息）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// 系统没有可用的默认输入设备。
    NoInputDevice,
    /// 读取默认输入配置失败。
    DefaultConfig(String),
    /// 默认采样格式不在支持范围内。
    UnsupportedFormat(String),
    /// 创建输入流失败（设备被占用或不可用等）。
    BuildStream(String),
    /// 启动输入流失败。
    Play(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::NoInputDevice => write!(f, "未找到可用的默认麦克风设备"),
            CaptureError::DefaultConfig(reason) => {
                write!(f, "读取默认麦克风配置失败：{reason}")
            }
            CaptureError::UnsupportedFormat(format) => {
                write!(f, "不支持的麦克风采样格式：{format}")
            }
            CaptureError::BuildStream(reason) => write!(f, "打开麦克风采集流失败：{reason}"),
            CaptureError::Play(reason) => write!(f, "启动麦克风采集流失败：{reason}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// 已启动的默认输入采集流。持有 cpal `Stream` 保活；停止时先 `pause` 再丢弃流。
pub struct CaptureHandle {
    stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
    dropped_blocks: Arc<AtomicU64>,
    callback_errors: Arc<AtomicU64>,
}

impl CaptureHandle {
    /// 设备原生采样率（Hz）。
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 设备原生声道数。
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// 因有界通道满（或接收端关闭）而丢弃的采集块数。
    pub fn dropped_blocks(&self) -> u64 {
        self.dropped_blocks.load(Ordering::Relaxed)
    }

    /// 音频设备错误回调次数（错误已打印到 stderr，不中断会话）。
    pub fn callback_errors(&self) -> u64 {
        self.callback_errors.load(Ordering::Relaxed)
    }

    /// 暂停并丢弃采集流，释放默认输入设备供其他程序打开。
    pub fn stop(self) {
        let _ = self.stream.pause();
        drop(self.stream);
    }
}

/// 打开系统默认输入设备的默认配置（共享模式）输入流并开始采集。
pub fn start_default_input(tx: SyncSender<Vec<f32>>) -> Result<CaptureHandle, CaptureError> {
    start_input(None, tx)
}

/// 打开指定输入设备（`None`/未找到时回退系统默认）的默认配置输入流并开始采集。
///
/// 回调把设备格式归一化为单声道 f32（多声道算术平均下混），通过 `tx` 的
/// `try_send` 发送，容量 [`CAPTURE_CHANNEL_CAPACITY`] 块；满则丢弃并计数。
pub fn start_input(
    device_id: Option<&str>,
    tx: SyncSender<Vec<f32>>,
) -> Result<CaptureHandle, CaptureError> {
    let device = crate::audio::devices::find_input_device(device_id)
        .ok_or(CaptureError::NoInputDevice)?;
    let supported = device
        .default_input_config()
        .map_err(|e| CaptureError::DefaultConfig(e.to_string()))?;
    let sample_format = supported.sample_format();
    let config = supported.config();
    let sample_rate = config.sample_rate.0;
    let channels = config.channels;

    let dropped_blocks = Arc::new(AtomicU64::new(0));
    let callback_errors = Arc::new(AtomicU64::new(0));

    let stream = match sample_format {
        SampleFormat::F32 => build_input_stream::<f32>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::F64 => build_input_stream::<f64>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::I16 => build_input_stream::<i16>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::I32 => build_input_stream::<i32>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::I8 => build_input_stream::<i8>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::U16 => build_input_stream::<u16>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::U32 => build_input_stream::<u32>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        SampleFormat::U8 => build_input_stream::<u8>(
            &device,
            &config,
            channels,
            tx,
            dropped_blocks.clone(),
            callback_errors.clone(),
        ),
        other => Err(CaptureError::UnsupportedFormat(other.to_string())),
    }?;

    stream
        .play()
        .map_err(|e| CaptureError::Play(e.to_string()))?;

    Ok(CaptureHandle {
        stream,
        sample_rate,
        channels,
        dropped_blocks,
        callback_errors,
    })
}

/// 以具体采样类型构建输入流：回调内下混为单声道 f32 并 `try_send`。
fn build_input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: u16,
    tx: SyncSender<Vec<f32>>,
    dropped_blocks: Arc<AtomicU64>,
    callback_errors: Arc<AtomicU64>,
) -> Result<cpal::Stream, CaptureError>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let channel_count = usize::from(channels);
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if channel_count == 0 || data.is_empty() {
                    return;
                }
                // 仅一次与回调块等大的单声道缓冲分配；不做锁等待与模型调用。
                let mono = downmix_to_mono(data, channel_count);
                if mono.is_empty() {
                    return;
                }
                if tx.try_send(mono).is_err() {
                    dropped_blocks.fetch_add(1, Ordering::Relaxed);
                }
            },
            move |err| {
                callback_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("麦克风采集流错误：{err}");
            },
            None,
        )
        .map_err(|e| CaptureError::BuildStream(e.to_string()))
}

/// 多声道交错采样 → 单声道 f32：每帧各声道算术平均下混，丢弃不足一帧的尾部。
fn downmix_to_mono<T>(data: &[T], channels: usize) -> Vec<f32>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    if channels == 0 || data.is_empty() {
        return Vec::new();
    }
    let frames = data.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let inv = 1.0f32 / channels as f32;
    for frame in data.chunks_exact(channels) {
        let mut sum = 0.0f32;
        for &sample in frame {
            sum += f32::from_sample(sample);
        }
        mono.push(sum * inv);
    }
    mono
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn downmix_averages_channels_arithmetically() {
        // 双声道交错：[0.8, 0.2] → 0.5；[0.4, 0.0] → 0.2
        let data = [0.8f32, 0.2, 0.4, 0.0];
        let mono = downmix_to_mono(&data, 2);
        assert_eq!(mono.len(), 2);
        assert!((mono[0] - 0.5).abs() < 1e-6, "实际 {}", mono[0]);
        assert!((mono[1] - 0.2).abs() < 1e-6, "实际 {}", mono[1]);

        // 四声道交错：[1,1,1,1] → 1.0；i16 采样同样归一化
        let quad = [1.0f32, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let mono = downmix_to_mono(&quad, 4);
        assert_eq!(mono, vec![1.0, 0.0]);

        let ints = [i16::MAX, i16::MAX, 0i16, 0i16];
        let mono = downmix_to_mono(&ints, 2);
        assert!((mono[0] - 1.0).abs() < 1e-4, "实际 {}", mono[0]);
        assert_eq!(mono[1], 0.0);
    }

    #[test]
    fn mic_worker_real_microphone_smoke() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过真实麦克风冒烟测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(CAPTURE_CHANNEL_CAPACITY);
        let handle = match start_default_input(tx) {
            Ok(handle) => handle,
            Err(err) => {
                println!("跳过真实麦克风冒烟测试（默认输入设备不可用）：{err}");
                return;
            }
        };
        assert!(handle.sample_rate() > 0);
        assert!(handle.channels() >= 1);

        // 运行几百毫秒：采集回调持续执行且不崩溃；有数据则确认是有限值。
        std::thread::sleep(Duration::from_millis(350));
        let mut blocks = 0usize;
        while let Ok(block) = rx.try_recv() {
            blocks += 1;
            assert!(
                block.iter().all(|s| s.is_finite()),
                "采集回调输出的单声道采样必须是有限值"
            );
        }
        println!(
            "真实麦克风冒烟：{} Hz / {} 声道，350ms 收到 {blocks} 块（丢弃 {} 块，错误 {} 次）",
            handle.sample_rate(),
            handle.channels(),
            handle.dropped_blocks(),
            handle.callback_errors()
        );

        // 停止后设备应可复用：释放流并等待设备释放，再重新打开（允许短暂重试）。
        handle.stop();
        std::thread::sleep(Duration::from_millis(100));
        let mut last_err = None;
        let mut reopened = false;
        for _ in 0..10 {
            let (tx2, rx2) = std::sync::mpsc::sync_channel(CAPTURE_CHANNEL_CAPACITY);
            match start_default_input(tx2) {
                Ok(handle2) => {
                    std::thread::sleep(Duration::from_millis(80));
                    drop(handle2);
                    drop(rx2);
                    reopened = true;
                    break;
                }
                Err(err) => {
                    last_err = Some(err);
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        assert!(
            reopened,
            "停止采集后默认输入设备应可再次打开：{}",
            last_err.map(|e| e.to_string()).unwrap_or_default()
        );
    }
}
