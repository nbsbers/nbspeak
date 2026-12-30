//! 设置页“测音”：采集选中输入设备，经过与语音相同的处理链路后直接播放。
//!
//! 处理链路复用 [`MicProcessor`](crate::audio::mic::MicProcessor)：按配置顺序与开关执行
//! 噪声门限、音量归一化与 GigaEdge 降噪；处理结果写入只有一路源的混音器，由
//! [`OutputPlayer`] 播放到选中输出设备。关闭时按顺序停止采集、停止处理线程并关闭播放。

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::audio::capture::{self, CAPTURE_CHANNEL_CAPACITY};
use crate::audio::chain::{ChainNode, default_chain};
use crate::audio::mic::{self, FRAME_QUEUE_CAPACITY, SILENCE_DBFS, load_meter_db};
use crate::audio::playback::{MIX_BUFFER_SAMPLES, Mixer, OutputPlayer};
use crate::session::notices::WARN_DENOISE_UNAVAILABLE;

/// 测音输入参数。
#[derive(Debug, Clone)]
pub struct MicTestOptions {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub threshold_db: i32,
    pub chain: Vec<ChainNode>,
}

impl MicTestOptions {
    pub fn new(
        input_device: Option<String>,
        output_device: Option<String>,
        threshold_db: i32,
    ) -> Self {
        MicTestOptions {
            input_device,
            output_device,
            threshold_db,
            chain: default_chain(),
        }
    }
}

/// 已启动的测音会话句柄。停止时同步等待后台线程释放音频设备。
pub struct MicTestSession {
    stop: Arc<AtomicBool>,
    meter: Arc<AtomicU32>,
    threshold: Arc<AtomicI32>,
    warnings: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl MicTestSession {
    /// 当前处理后的麦克风电平（dBFS；低于门限被门限裁剪后为 -120）。
    pub fn meter_db(&self) -> f32 {
        load_meter_db(&self.meter)
    }

    /// 共享电平原子量（供 UI 定时刷新）。
    pub fn meter_shared(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.meter)
    }

    /// 共享停止标志；会话结束后置真。
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// 共享一次性警告槽位。
    pub fn warning_shared(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.warnings)
    }

    /// 取出一条运行时警告（若有）。
    pub fn take_warning(&self) -> Option<String> {
        self.warnings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// 更新噪声门限（下一拍生效）。
    pub fn set_threshold_db(&self, db: i32) {
        self.threshold
            .store(db.clamp(-60, -20), Ordering::Relaxed);
    }

    /// 停止测音并等待音频线程退出；可重复调用。
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for MicTestSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_warning_once(slot: &Arc<Mutex<Option<String>>>, message: &str) {
    let mut guard = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        *guard = Some(message.to_string());
    }
}

fn send_startup(ready: &mut Option<SyncSender<Result<(), String>>>, result: Result<(), String>) {
    if let Some(tx) = ready.take() {
        let _ = tx.send(result);
    }
}

/// 启动测音流程：创建设备与处理线程后返回句柄。
///
/// 启动失败（无输入/输出设备或设备配置不支持）时同步返回可读消息，不留下后台线程。
pub fn start(options: MicTestOptions) -> Result<MicTestSession, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let meter = Arc::new(AtomicU32::new(SILENCE_DBFS.to_bits()));
    let threshold = Arc::new(AtomicI32::new(options.threshold_db.clamp(-60, -20)));
    let warnings = Arc::new(Mutex::new(None));
    let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);

    let thread_stop = Arc::clone(&stop);
    let thread_meter = Arc::clone(&meter);
    let thread_threshold = Arc::clone(&threshold);
    let thread_warnings = Arc::clone(&warnings);
    let thread = thread::Builder::new()
        .name("nbspeak mic test".to_string())
        .spawn(move || {
            run_monitor(
                options,
                Some(ready_tx),
                thread_stop,
                thread_meter,
                thread_threshold,
                thread_warnings,
            );
        })
        .map_err(|err| format!("启动测音失败：{err}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(MicTestSession {
            stop,
            meter,
            threshold,
            warnings,
            thread: Some(thread),
        }),
        Ok(Err(message)) => {
            let _ = thread.join();
            Err(message)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = thread.join();
            Err("启动测音超时".to_string())
        }
    }
}

fn run_monitor(
    options: MicTestOptions,
    mut ready: Option<SyncSender<Result<(), String>>>,
    stop: Arc<AtomicBool>,
    meter: Arc<AtomicU32>,
    threshold: Arc<AtomicI32>,
    warnings: Arc<Mutex<Option<String>>>,
) {
    // 输出设备先打开；失败时不占用输入设备。
    let mixer = Arc::new(Mutex::new(Mixer::<String>::new(MIX_BUFFER_SAMPLES)));
    {
        let mut guard = mixer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.add_source("monitor".to_string());
        guard.set_master_gain(1.0);
    }
    let mut player = match OutputPlayer::open(
        Arc::clone(&mixer),
        options.output_device.as_deref(),
    ) {
        Ok(player) => player,
        Err(err) => {
            send_startup(&mut ready, Err(format!("输出设备不可用：{err}")));
            stop.store(true, Ordering::SeqCst);
            return;
        }
    };

    let (capture_tx, capture_rx) = std_mpsc::sync_channel(CAPTURE_CHANNEL_CAPACITY);
    let capture = match capture::start_input(options.input_device.as_deref(), capture_tx) {
        Ok(capture) => capture,
        Err(err) => {
            player.shutdown();
            send_startup(&mut ready, Err(format!("麦克风不可用：{err}")));
            stop.store(true, Ordering::SeqCst);
            return;
        }
    };

    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
    let mut config = mic::MicWorkerConfig::new(capture.sample_rate(), frame_tx);
    config.threshold_db = Arc::clone(&threshold);
    config.meter_db = Arc::clone(&meter);
    config.chain = options.chain;
    let denoise_warnings = Arc::clone(&warnings);
    config.on_degraded = Some(Box::new(move || {
        set_warning_once(&denoise_warnings, WARN_DENOISE_UNAVAILABLE);
    }));
    let worker = mic::spawn_mic_worker(capture_rx, config);

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            capture.stop();
            let _ = worker.stop();
            player.shutdown();
            send_startup(&mut ready, Err(format!("启动测音失败：{err}")));
            stop.store(true, Ordering::SeqCst);
            return;
        }
    };

    send_startup(&mut ready, Ok(()));

    let key = "monitor".to_string();
    runtime.block_on(async {
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            match tokio::time::timeout(Duration::from_millis(50), frame_rx.recv()).await {
                Ok(Some(frame)) => {
                    let samples: Vec<f32> = frame
                        .data
                        .iter()
                        .map(|sample| f32::from(*sample) / 32_768.0)
                        .collect();
                    let mut guard = mixer
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.push(&key, &samples);
                }
                Ok(None) => break,
                Err(_) => {}
            }
            if let Some(err) = player.try_recv_error() {
                set_warning_once(&warnings, &format!("输出设备不可用：{err}"));
            }
        }
    });

    // 释放顺序：停采集 → 停处理线程（销毁降噪/AEC）→ 关闭播放并清空混音器。
    capture.stop();
    let _ = worker.stop();
    player.shutdown();
    stop.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_slot_keeps_first_message_only() {
        let slot = Arc::new(Mutex::new(None));
        set_warning_once(&slot, WARN_DENOISE_UNAVAILABLE);
        set_warning_once(&slot, "输出设备不可用");
        assert_eq!(slot.lock().unwrap().as_deref(), Some(WARN_DENOISE_UNAVAILABLE));
    }

    #[test]
    fn threshold_clamp_matches_session_range() {
        let threshold = Arc::new(AtomicI32::new(-40));
        // 通过公开 setter 的边界逻辑验证（不启动真实设备）。
        let session = MicTestSession {
            stop: Arc::new(AtomicBool::new(false)),
            meter: Arc::new(AtomicU32::new(SILENCE_DBFS.to_bits())),
            threshold,
            warnings: Arc::new(Mutex::new(None)),
            thread: None,
        };
        session.set_threshold_db(-999);
        assert_eq!(session.threshold.load(Ordering::Relaxed), -60);
        session.set_threshold_db(-1);
        assert_eq!(session.threshold.load(Ordering::Relaxed), -20);
        assert_eq!(session.meter_db(), SILENCE_DBFS);
        mic::store_meter_db(&session.meter, -30.0);
        assert_eq!(session.meter_db(), -30.0);
    }
}
