//! 麦克风链路与会话的桥接：发布 microphone 轨道、启动采集与处理线程、发送任务。

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

use livekit::prelude::{
    LocalAudioTrack, LocalTrack, Room, TrackPublishOptions, TrackSource,
};
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource};
use livekit::webrtc::prelude::AudioFrame;

use crate::audio::capture::{self, CaptureHandle, CAPTURE_CHANNEL_CAPACITY};
use crate::audio::chain::{ChainNode, default_chain};
use crate::audio::mic::{self, MicWorker, FRAME_QUEUE_CAPACITY};
use crate::session::notices::{WARN_DENOISE_UNAVAILABLE, WARN_MIC_UNAVAILABLE};
use crate::session::runner::SessionEvent;

/// 会话麦克风附加处理选项（来自本地音频偏好）。
#[derive(Clone)]
pub struct MicProcessingOptions {
    pub chain: Vec<ChainNode>,
}

impl Default for MicProcessingOptions {
    fn default() -> Self {
        MicProcessingOptions {
            chain: default_chain(),
        }
    }
}

/// 帧发送端：真实实现送入 LiveKit NativeAudioSource；测试用桩记录或注入失败。
pub trait MicOutput: Send + Sync + 'static {
    /// 设置本机轨道静音（真实实现调用 `LocalAudioTrack::mute/unmute`）。
    fn set_muted(&self, muted: bool);
    /// 送一帧到房间音频源。
    fn deliver(
        &self,
        frame: AudioFrame<'static>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
}

/// 真实音频输出：轨道（静音控制）+ NativeAudioSource（推帧）。
pub struct LiveKitMicOutput {
    track: LocalAudioTrack,
    source: NativeAudioSource,
}

impl MicOutput for LiveKitMicOutput {
    fn set_muted(&self, muted: bool) {
        if muted {
            self.track.mute();
        } else {
            self.track.unmute();
        }
    }

    fn deliver(
        &self,
        frame: AudioFrame<'static>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        let source = self.source.clone();
        Box::pin(async move { source.capture_frame(&frame).await.map_err(|err| err.to_string()) })
    }
}

/// 发送任务：逐帧 deliver；失败只发一次警告并停止发送。
fn spawn_sender_task(
    output: Arc<dyn MicOutput>,
    mut frame_rx: tokio::sync::mpsc::Receiver<AudioFrame<'static>>,
    events: std_mpsc::Sender<SessionEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut failed = false;
        while let Some(frame) = frame_rx.recv().await {
            if failed {
                continue;
            }
            if let Err(err) = output.deliver(frame).await {
                failed = true;
                let _ = events.send(SessionEvent::Warning(format!(
                    "{WARN_MIC_UNAVAILABLE}（发布失败：{err}）"
                )));
            }
        }
    })
}

/// 会话中的麦克风链路。
pub struct MicSession {
    output: Arc<dyn MicOutput>,
    muted: Arc<AtomicBool>,
    capture: Option<CaptureHandle>,
    worker: Option<MicWorker>,
    sender_task: Option<tokio::task::JoinHandle<()>>,
}

impl MicSession {
    /// 发布 `microphone` 轨道并启动采集（指定输入设备，未选/找不到时默认输入设备）、处理线程与发送任务。
    /// 任一步失败返回可读警告文本，调用方显示警告且不离开房间。
    pub async fn start(
        room: &Room,
        muted: Arc<AtomicBool>,
        threshold_db: Arc<AtomicI32>,
        meter_db: Arc<AtomicU32>,
        input_device: Option<&str>,
        processing: MicProcessingOptions,
        events: std_mpsc::Sender<SessionEvent>,
    ) -> Result<MicSession, String> {
        // 采集失败则完全不发布轨道
        let (cap_tx, cap_rx) = std_mpsc::sync_channel(CAPTURE_CHANNEL_CAPACITY);
        let capture = capture::start_input(input_device, cap_tx)
            .map_err(|err| format!("{WARN_MIC_UNAVAILABLE}（{err}）"))?;
        let sample_rate = capture.sample_rate();

        // SDK 自带 APM 选项全部关闭，声音处理由采集线程的处理链显式完成。
        // 48 kHz 单声道；200ms 缓冲
        let source = NativeAudioSource::new(
            AudioSourceOptions {
                echo_cancellation: false,
                noise_suppression: false,
                auto_gain_control: false,
            },
            48_000,
            1,
            200,
        );
        let track = LocalAudioTrack::create_audio_track(
            "microphone",
            RtcAudioSource::Native(source.clone()),
        );
        room.local_participant()
            .publish_track(
                LocalTrack::Audio(track.clone()),
                TrackPublishOptions {
                    source: TrackSource::Microphone,
                    ..Default::default()
                },
            )
            .await
            .map_err(|err| format!("{WARN_MIC_UNAVAILABLE}（发布麦克风轨道失败：{err}）"))?;

        let initially_muted = muted.load(Ordering::SeqCst);
        let output: Arc<dyn MicOutput> = Arc::new(LiveKitMicOutput { track, source });
        let session = Self::assemble(
            output,
            muted,
            Some(capture),
            cap_rx,
            sample_rate,
            threshold_db,
            meter_db,
            processing,
            events,
        );
        if initially_muted {
            session.set_muted(true);
        }
        Ok(session)
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        output: Arc<dyn MicOutput>,
        muted: Arc<AtomicBool>,
        capture: Option<CaptureHandle>,
        capture_rx: std_mpsc::Receiver<Vec<f32>>,
        sample_rate: u32,
        threshold_db: Arc<AtomicI32>,
        meter_db: Arc<AtomicU32>,
        processing: MicProcessingOptions,
        events: std_mpsc::Sender<SessionEvent>,
    ) -> MicSession {
        let (frame_tx, frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let mut config = mic::MicWorkerConfig::new(sample_rate, frame_tx);
        config.muted = Arc::clone(&muted);
        config.threshold_db = threshold_db;
        config.meter_db = meter_db;
        config.chain = processing.chain;
        let degraded_events = events.clone();
        config.on_degraded = Some(Box::new(move || {
            let _ = degraded_events.send(SessionEvent::Warning(WARN_DENOISE_UNAVAILABLE.to_string()));
        }));
        let worker = mic::spawn_mic_worker(capture_rx, config);
        let sender_task = spawn_sender_task(Arc::clone(&output), frame_rx, events);
        MicSession {
            output,
            muted,
            capture,
            worker: Some(worker),
            sender_task: Some(sender_task),
        }
    }

    /// 静音控制：立即写原子量（采集线程马上停发帧），再调用轨道 mute/unmute。
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::SeqCst);
        self.output.set_muted(muted);
    }

    /// 因发送队列满/关闭而丢弃的帧数。
    pub fn dropped_frames(&self) -> u64 {
        self.worker.as_ref().map(|w| w.dropped_frames()).unwrap_or(0)
    }

    /// 按「停采集 → 停线程并销毁上下文 → 中止发送任务」释放。
    pub fn stop(&mut self) {
        if let Some(capture) = self.capture.take() {
            capture.stop();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.stop();
        }
        if let Some(task) = self.sender_task.take() {
            task.abort();
        }
    }
}

impl Drop for MicSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// 桩发送端：记录帧形状与静音调用；可注入失败或阻塞。
    #[derive(Default)]
    struct StubOutput {
        frames: Mutex<Vec<(u32, u32, u32, usize)>>,
        muted_calls: Mutex<Vec<bool>>,
        fail: AtomicBool,
        hang: AtomicBool,
        delivered: AtomicU32,
    }

    impl MicOutput for StubOutput {
        fn set_muted(&self, muted: bool) {
            self.muted_calls.lock().unwrap().push(muted);
        }

        fn deliver(
            &self,
            frame: AudioFrame<'static>,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            if self.hang.load(Ordering::SeqCst) {
                return Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    Ok(())
                });
            }
            if self.fail.load(Ordering::SeqCst) {
                return Box::pin(async { Err("注入失败".to_string()) });
            }
            self.frames.lock().unwrap().push((
                frame.sample_rate,
                frame.num_channels,
                frame.samples_per_channel,
                frame.data.len(),
            ));
            self.delivered.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    /// 高电平测试信号块（48 kHz 单声道，约 -6 dBFS 正弦）。
    fn loud_block(len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| 0.5 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin())
            .collect()
    }

    struct TestSession {
        session: MicSession,
        cap_tx: std_mpsc::SyncSender<Vec<f32>>,
        output: Arc<StubOutput>,
        muted: Arc<AtomicBool>,
        meter: Arc<AtomicU32>,
        events: std_mpsc::Receiver<SessionEvent>,
    }

    fn build_test_session() -> TestSession {
        let stub = Arc::new(StubOutput::default());
        let (cap_tx, cap_rx) = std_mpsc::sync_channel(CAPTURE_CHANNEL_CAPACITY);
        let (event_tx, events) = std_mpsc::channel();
        let muted = Arc::new(AtomicBool::new(false));
        let threshold = Arc::new(AtomicI32::new(mic::DEFAULT_THRESHOLD_DB));
        let meter = Arc::new(AtomicU32::new(mic::SILENCE_DBFS.to_bits()));
        let mut processing = MicProcessingOptions::default();
        // 本组测试验证链路与帧格式，关闭降噪以免真实模型并行初始化影响时序。
        processing.chain = crate::audio::chain::client_chain(false);
        let session = MicSession::assemble(
            Arc::clone(&stub) as Arc<dyn MicOutput>,
            Arc::clone(&muted),
            None,
            cap_rx,
            48_000,
            Arc::clone(&threshold),
            Arc::clone(&meter),
            processing,
            event_tx,
        );
        TestSession {
            session,
            cap_tx,
            output: stub,
            muted,
            meter,
            events,
        }
    }

    #[tokio::test]
    async fn mic_session_frames_reach_sink_as_20ms_frames() {
        let mut t = build_test_session();
        // 喂入约 300ms 高电平采集块（48 kHz 下每 10ms 一块 480 采样）
        let mut saw_non_silent_meter = false;
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
            if t.meter.load(Ordering::Relaxed) != mic::SILENCE_DBFS.to_bits() {
                saw_non_silent_meter = true;
            }
        }
        // 再等几拍让管线出帧
        tokio::time::sleep(Duration::from_millis(200)).await;
        let frames = t.output.frames.lock().unwrap().clone();
        assert!(!frames.is_empty(), "应有 20ms 帧进入发送端");
        for (rate, channels, per_channel, data_len) in frames {
            assert_eq!(rate, 48_000);
            assert_eq!(channels, 1);
            assert_eq!(per_channel, 960, "每帧恰好 20ms（960 采样）");
            assert_eq!(data_len, 960);
        }
        assert!(saw_non_silent_meter, "电平表应反映非静音帧");
        t.session.stop();
    }

    #[tokio::test]
    async fn mic_session_full_frame_queue_drops_without_blocking_worker() {
        let mut t = build_test_session();
        t.output.hang.store(true, Ordering::SeqCst);
        let feed_until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < feed_until {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // 队列 10 帧 + 发送任务正在 await 1 帧，之后 worker 只丢帧不阻塞
        assert!(t.session.dropped_frames() > 0, "队列满后应丢帧并计数");
        let started = Instant::now();
        t.session.stop();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "停止不应被阻塞的发送任务拖住"
        );
    }

    #[tokio::test]
    async fn mic_session_mute_stops_frames_and_calls_track_mute() {
        let mut t = build_test_session();
        let feed_until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < feed_until {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        let before = t.output.delivered.load(Ordering::SeqCst);
        assert!(before > 0, "静音前应有帧发出");

        // 静音：原子量立即生效 + 调用 mute()
        t.session.set_muted(true);
        assert!(t.muted.load(Ordering::SeqCst));
        assert_eq!(*t.output.muted_calls.lock().unwrap().last().unwrap(), true);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let after_mute = t.output.delivered.load(Ordering::SeqCst);

        let feed_until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < feed_until {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            t.output.delivered.load(Ordering::SeqCst),
            after_mute,
            "静音期间不得产生任何待发送帧"
        );

        // 取消静音：调用 unmute()，下一拍按门限立即恢复放行
        t.session.set_muted(false);
        assert!(!t.muted.load(Ordering::SeqCst));
        assert_eq!(*t.output.muted_calls.lock().unwrap().last().unwrap(), false);
        let feed_until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < feed_until {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            t.output.delivered.load(Ordering::SeqCst) > after_mute,
            "取消静音后门限满足应立即恢复发送"
        );
        t.session.stop();
    }

    #[tokio::test]
    async fn mic_session_publish_failure_only_warns_once() {
        let mut t = build_test_session();
        t.output.fail.store(true, Ordering::SeqCst);
        let feed_until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < feed_until {
            let _ = t.cap_tx.try_send(loud_block(480));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;

        let mut warnings = 0;
        let mut ended = 0;
        while let Ok(event) = t.events.try_recv() {
            match event {
                SessionEvent::Warning(msg) => {
                    assert!(msg.contains(WARN_MIC_UNAVAILABLE), "警告文本：{msg}");
                    warnings += 1;
                }
                SessionEvent::Ended(_) => ended += 1,
                _ => {}
            }
        }
        assert_eq!(warnings, 1, "发布失败只产生一条警告");
        assert_eq!(ended, 0, "发布失败不得结束会话");
        t.session.stop();
    }
}
