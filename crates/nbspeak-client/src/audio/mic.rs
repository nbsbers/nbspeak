//! 麦克风链路：门限状态机（纯逻辑）、GigaEdge 管线包装与采集处理线程。
//!
//! 门限状态机（spec：每帧电平与门限比较，低于门限保持 300ms 后转静音帧）：
//! - 对 48 kHz 单声道帧计算 RMS dBFS（全零帧按 -120 dBFS 处理）；
//! - 电平 ≥ 门限：立即放行该帧（逐采样原样），保持计数重置为 [`HOLD_FRAMES`]；
//! - 电平 < 门限 且保持计数 > 0：放行该帧，计数减 1（最后一个达标帧后的
//!   第 1..15 个后续帧仍放行，第 16 个后续帧起全零）；
//! - 否则：静音（调用方发布全零帧）；
//! - 保持期内重新达标：重新计 300ms；
//! - 静音时状态机重置为关闭（静音键优先于门限）。
//!
//! 采集处理线程：
//! `设备块 → 重采样 → 48k 输入积压（200ms 上限）→ 每 20ms 节拍取 960 采样
//! → 可配置顺序的声音处理链（噪声门限 / 音量归一化 / GigaEdge 降噪）
//! → i16 AudioFrame → 容量 10 的 tokio 有界通道`。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use livekit::webrtc::prelude::AudioFrame;
use tokio::sync::mpsc::error::TrySendError;

use super::chain::{ChainNode, ProcessingNode, default_chain, normalize_chain};
use super::normalizer::VolumeNormalizer;
use super::resample::Resampler;
use crate::gigaedge::{GigaEdge, GigaEdgeError};

/// 20ms @ 48 kHz 帧长。
pub const FRAME_SAMPLES: usize = 960;

/// 全零帧的 dBFS 表示。
pub const SILENCE_DBFS: f32 = -120.0;

/// 门限包络释放系数（约 10ms 时间常数 @ 48 kHz）。
const GATE_ENVELOPE_RELEASE: f32 = 0.998;

/// 连续噪声门限：逐采样跟踪包络，门限以下按平方向下扩展衰减，门限以上原样放行。
/// 不做整帧判定，也不保留 300ms 硬保持，帧内低于门限的部分会被持续压低。
#[derive(Debug)]
pub struct NoiseGate {
    envelope: f32,
}

impl NoiseGate {
    pub fn new() -> NoiseGate {
        NoiseGate { envelope: 0.0 }
    }

    /// 重置包络状态（本机静音时调用）。
    pub fn reset(&mut self) {
        self.envelope = 0.0;
    }

    /// 逐采样处理一帧；`threshold_db` 为 RMS 门限（dBFS）。
    pub fn process_frame(&mut self, frame: &mut [f32], threshold_db: f32) {
        let threshold_rms = 10.0f32.powf(threshold_db / 20.0);
        // 包络跟踪峰值，因此把 RMS 门限换算为峰值门限（正弦峰值 = RMS * √2）。
        let threshold_peak = threshold_rms * std::f32::consts::SQRT_2;
        if threshold_peak <= 0.0 || !threshold_peak.is_finite() {
            return;
        }
        for sample in frame.iter_mut() {
            if !sample.is_finite() {
                *sample = 0.0;
                continue;
            }
            let abs = sample.abs();
            if abs >= self.envelope {
                self.envelope = abs;
            } else {
                self.envelope *= GATE_ENVELOPE_RELEASE;
            }
            let gain = if self.envelope >= threshold_peak {
                1.0
            } else {
                let ratio = self.envelope / threshold_peak;
                ratio * ratio
            };
            *sample *= gain;
        }
    }
}

impl Default for NoiseGate {
    fn default() -> Self {
        Self::new()
    }
}

/// 计算 48 kHz 单声道帧的 RMS 电平（dBFS）。全零帧（或全零附近）返回 -120。
pub fn rms_dbfs(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return SILENCE_DBFS;
    }
    let sum_sq: f64 = frame.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    let mean_sq = sum_sq / frame.len() as f64;
    if mean_sq <= f64::EPSILON {
        return SILENCE_DBFS;
    }
    (10.0 * mean_sq.log10()) as f32
}

// ===== GigaEdge 管线级安全包装 =====

/// quality48 契约：SDK 输入块必须是 768 采样（16ms 跳步 @ 48kHz）的倍数。
pub const SDK_BLOCK_SAMPLES: usize = 768;
/// 输出 FIFO 上限：80ms @ 48kHz = 3840 采样。
pub const OUTPUT_FIFO_LIMIT_SAMPLES: usize = 3840;
/// 输入积压上限：200ms @ 48kHz = 9600 采样。
pub const INPUT_BACKLOG_LIMIT_SAMPLES: usize = 9600;
/// 采集回调到处理线程的有界同步通道容量（块数）。
pub const CAPTURE_CHANNEL_CAPACITY: usize = 8;
/// 处理线程到发送方的有界异步通道容量（帧数）。
pub const FRAME_QUEUE_CAPACITY: usize = 10;
/// 门限默认值（整数 dBFS，对应发行版默认 -45 dBFS）。
pub const DEFAULT_THRESHOLD_DB: i32 = -45;
/// 20ms 节拍间隔。
pub const BEAT_INTERVAL: Duration = Duration::from_millis(20);

/// 降噪后端抽象：真实实现包装 [`GigaEdge`]，测试可注入返回错误的桩。
pub trait DenoiseBackend {
    /// 处理一段输入（调用方保证长度为 768 的倍数），返回写入 `output` 的采样数。
    fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<usize, GigaEdgeError>;
}

impl DenoiseBackend for GigaEdge {
    fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<usize, GigaEdgeError> {
        GigaEdge::process(self, input, output)
    }
}

/// 管线每一拍的输出。
#[derive(Debug, Clone)]
pub struct BeatOutput {
    /// 恰好 [`FRAME_SAMPLES`] 个采样（降噪结果或降级后的原始输入直通）。
    pub frame: Vec<f32>,
    /// 本拍刚刚进入降级态（供测试与调试）。
    pub just_degraded: bool,
    /// 一次性“降噪不可用”通知标志（仅在首次进入降级态后的第一拍为真）。
    pub degraded_notice: bool,
}

/// GigaEdge 管线：输入累加（768 倍数喂 SDK）→ 降噪 → 输出 FIFO（80ms 上限）
/// → 每拍恰好 960 采样帧（不足补零）。
///
/// 同步结构，创建/使用/销毁必须发生在同一线程（采集处理线程），满足 GigaEdge
/// 的线程亲和要求。降级后不再调用后端：直接以每拍当前输入帧直通。
pub struct DenoisePipeline {
    /// `None` 表示已降级为直通模式（初始化失败或处理出错后释放后端上下文）。
    backend: Option<Box<dyn DenoiseBackend>>,
    /// 尚未喂给 SDK 的 48 kHz 输入余数（长度恒 < 768）。
    input_accum: VecDeque<f32>,
    /// SDK 输出 FIFO（长度限制在 80ms 内）。
    output_fifo: VecDeque<f32>,
    /// 复用缓冲：本轮喂给 SDK 的 768 倍数输入块。
    chunk_in: Vec<f32>,
    /// 复用缓冲：SDK 输出临时缓冲（按输入 4 倍 + 一个块提供）。
    chunk_out: Vec<f32>,
    /// 一次性通知是否尚未发出（初始化失败或处理出错时置位）。
    notice_pending: bool,
}

impl DenoisePipeline {
    /// 用注入的降噪后端创建管线（正常降噪态）。
    pub fn from_backend(backend: Box<dyn DenoiseBackend>) -> DenoisePipeline {
        DenoisePipeline {
            backend: Some(backend),
            input_accum: VecDeque::new(),
            output_fifo: VecDeque::new(),
            chunk_in: Vec::new(),
            chunk_out: Vec::new(),
            notice_pending: false,
        }
    }

    /// 直接以直通/降级态创建管线（模拟初始化失败：首拍发出一次降噪不可用通知）。
    pub fn degraded() -> DenoisePipeline {
        DenoisePipeline {
            notice_pending: true,
            ..Self::passthrough()
        }
    }

    /// 直通态且不触发降噪不可用通知（降噪开关关闭时不加载模型）。
    pub fn passthrough() -> DenoisePipeline {
        DenoisePipeline {
            backend: None,
            input_accum: VecDeque::new(),
            output_fifo: VecDeque::new(),
            chunk_in: Vec::new(),
            chunk_out: Vec::new(),
            notice_pending: false,
        }
    }

    /// 打开固定 `quality48` ONNX 模型；初始化失败时返回降级直通管线并排队一次通知。
    pub fn open_default() -> DenoisePipeline {
        match GigaEdge::open_default(48000) {
            Ok(giga) => DenoisePipeline::from_backend(Box::new(giga)),
            Err(_) => DenoisePipeline::degraded(),
        }
    }

    /// 是否已处于直通降级态（测试与调试用）。
    pub fn is_degraded(&self) -> bool {
        self.backend.is_none()
    }

    /// 取出一次性“降噪不可用”通知标志：每个降级事件只会返回一次 true。
    pub fn take_degraded_notice(&mut self) -> bool {
        if self.notice_pending {
            self.notice_pending = false;
            true
        } else {
            false
        }
    }

    /// 输入累加器余数长度（测试用）。
    pub fn input_remainder_len(&self) -> usize {
        self.input_accum.len()
    }

    /// 输出 FIFO 当前长度（测试用）。
    pub fn output_fifo_len(&self) -> usize {
        self.output_fifo.len()
    }

    /// 处理一拍：`input` 为当前 960 采样的 48 kHz 单声道输入帧。
    ///
    /// - 正常：把输入加入累加器，抽出全部 768 的倍数喂给 SDK，可变长度输出追加到
    ///   输出 FIFO（超 80ms 丢最旧），再从 FIFO 取 960 采样（不足补零）。
    /// - 初始化失败或本拍处理出错：丢弃输入余数与输出 FIFO、释放后端，本拍及之后
    ///   直接以当前输入帧直通；首次降级拍置 `just_degraded` 与 `degraded_notice`。
    pub fn process_beat(&mut self, input: &[f32]) -> BeatOutput {
        // 已降级：纯直通，当前输入帧就是输出帧。
        if self.backend.is_none() {
            let degraded_notice = self.take_degraded_notice();
            return BeatOutput {
                frame: fit_current_frame(input),
                just_degraded: false,
                degraded_notice,
            };
        }

        self.input_accum.extend(input.iter().copied());
        let usable = (self.input_accum.len() / SDK_BLOCK_SAMPLES) * SDK_BLOCK_SAMPLES;
        if usable == 0 {
            // 没有够一个 SDK 块：模型不前进，仅从输出 FIFO 取帧（不足补零）。
            return BeatOutput {
                frame: take_frame(&mut self.output_fifo),
                just_degraded: false,
                degraded_notice: false,
            };
        }

        self.chunk_in.clear();
        self.chunk_in.extend(self.input_accum.drain(..usable));
        let input_len = self.chunk_in.len();
        // SDK 输出容量保守给 4 倍输入 + 一个块；不足会返回 Overflow 触发降级。
        let capacity = input_len
            .saturating_mul(4)
            .saturating_add(SDK_BLOCK_SAMPLES);
        if self.chunk_out.len() < capacity {
            self.chunk_out.resize(capacity, 0.0);
        }

        let result = match self.backend.as_mut() {
            Some(backend) => backend.process(&self.chunk_in, &mut self.chunk_out[..capacity]),
            None => unreachable!("上方已检查后端存在"),
        };

        match result {
            Ok(produced) if produced <= capacity => {
                self.output_fifo
                    .extend(self.chunk_out[..produced].iter().copied());
                let excess = self
                    .output_fifo
                    .len()
                    .saturating_sub(OUTPUT_FIFO_LIMIT_SAMPLES);
                if excess > 0 {
                    self.output_fifo.drain(..excess);
                }
                BeatOutput {
                    frame: take_frame(&mut self.output_fifo),
                    just_degraded: false,
                    degraded_notice: false,
                }
            }
            // 错误（含输出超容量）：丢弃后端与旧 FIFO，本拍直接直通。
            _ => self.degrade_with(input),
        }
    }

    /// 切换到降级直通态：释放降噪上下文、丢弃 FIFO 与输入余数、排队一次性通知。
    fn degrade_with(&mut self, current_input: &[f32]) -> BeatOutput {
        self.backend = None;
        self.input_accum.clear();
        self.output_fifo.clear();
        self.chunk_in.clear();
        self.chunk_out.clear();
        self.notice_pending = true;
        let degraded_notice = self.take_degraded_notice();
        BeatOutput {
            frame: fit_current_frame(current_input),
            just_degraded: true,
            degraded_notice,
        }
    }
}

/// 把当前输入装配为恰好 960 采样（不足补零，超出截断）。
fn fit_current_frame(input: &[f32]) -> Vec<f32> {
    let mut frame = vec![0.0f32; FRAME_SAMPLES];
    let n = input.len().min(FRAME_SAMPLES);
    frame[..n].copy_from_slice(&input[..n]);
    frame
}

/// 从 FIFO 队首取出恰好 960 采样一帧，不足部分补零。
fn take_frame(fifo: &mut VecDeque<f32>) -> Vec<f32> {
    let mut frame = Vec::with_capacity(FRAME_SAMPLES);
    for _ in 0..FRAME_SAMPLES {
        frame.push(fifo.pop_front().unwrap_or(0.0));
    }
    frame
}

// ===== 处理核心与采集处理线程 =====

/// 把 48 kHz 单声道 f32 帧转换为 LiveKit i16 `AudioFrame`。
///
/// 逐采样 `clamp(-1.0, 1.0) * 32767.0` 四舍五入；NaN 视为 0。
fn f32_frame_to_audio_frame(frame: &[f32]) -> AudioFrame<'static> {
    let data: Vec<i16> = frame
        .iter()
        .map(|&sample| {
            let clamped = if sample.is_nan() {
                0.0
            } else {
                sample.clamp(-1.0, 1.0)
            };
            (clamped * 32767.0).round() as i16
        })
        .collect();
    AudioFrame {
        data: data.into(),
        sample_rate: 48_000,
        num_channels: 1,
        samples_per_channel: FRAME_SAMPLES as u32,
    }
}

/// 把 f32 dBFS 写入电平原子量（`AtomicU32` 存 f32 位模式）。
pub fn store_meter_db(meter: &AtomicU32, dbfs: f32) {
    meter.store(dbfs.to_bits(), Ordering::Relaxed);
}

/// 从电平原子量读取 f32 dBFS。
pub fn load_meter_db(meter: &AtomicU32) -> f32 {
    f32::from_bits(meter.load(Ordering::Relaxed))
}

/// 采集处理核心（不依赖真实时间与线程，便于注入合成块测试）。
///
/// 持有流式重采样器、48 kHz 输入积压、可配置顺序的声音处理链节点。
/// 由采集处理线程独占使用；`process_beat` 每拍调用一次。
pub struct MicProcessor {
    resampler: Resampler,
    /// 重采样后的 48 kHz 输入积压（上限 200ms，超出丢最旧）。
    input_backlog: VecDeque<f32>,
    resample_scratch: Vec<f32>,
    pipeline: DenoisePipeline,
    gate: NoiseGate,
    normalizer: VolumeNormalizer,
    chain: Vec<ChainNode>,
}

/// 一拍处理结果（供工作线程发送/通知）。
pub struct BeatResult {
    /// 本拍应交给发送方的帧；静音（muted）时为 `None`（丢弃）。
    pub frame: Option<AudioFrame<'static>>,
    /// 本拍是否有一次性“降噪不可用”通知。
    pub degraded_notice: bool,
}

impl MicProcessor {
    /// 创建处理器（默认链路）；`device_rate` 为采集设备原生采样率。
    pub fn new(device_rate: u32, pipeline: DenoisePipeline) -> MicProcessor {
        Self::new_with_chain(device_rate, pipeline, default_chain())
    }

    /// 创建处理器并指定处理链顺序/启用状态。
    pub fn new_with_chain(
        device_rate: u32,
        pipeline: DenoisePipeline,
        chain: Vec<ChainNode>,
    ) -> MicProcessor {
        MicProcessor {
            resampler: Resampler::new(device_rate, 48_000),
            input_backlog: VecDeque::new(),
            resample_scratch: Vec::new(),
            pipeline,
            gate: NoiseGate::new(),
            normalizer: VolumeNormalizer::new(),
            chain: normalize_chain(chain),
        }
    }

    /// 喂入一块设备原生采样（单声道），重采样到 48 kHz 后追加到输入积压；
    /// 积压超过 200ms（9600 采样）时从队首丢弃最旧数据。
    pub fn push_device_block(&mut self, samples: &[f32]) {
        self.resample_scratch.clear();
        self.resampler
            .process_into(samples, &mut self.resample_scratch);
        self.input_backlog
            .extend(self.resample_scratch.iter().copied());
        let excess = self
            .input_backlog
            .len()
            .saturating_sub(INPUT_BACKLOG_LIMIT_SAMPLES);
        if excess > 0 {
            self.input_backlog.drain(..excess);
        }
    }

    /// 处理一拍：取 960 个 48k 输入采样 → 按配置顺序执行声音处理链 → i16 帧。
    ///
    /// - 电平表显示门限处理后的电平：门限节点处理后为该处帧 RMS dBFS，
    ///   门限未启用时为原始帧 RMS dBFS，本地静音时为 [`SILENCE_DBFS`]。
    /// - 本地静音时仍继续走后续处理保持状态，但丢弃输出帧并重置门限；
    ///   取消静音后的下一拍立即恢复处理。
    pub fn process_beat(
        &mut self,
        muted: bool,
        threshold_db: f32,
        meter: &AtomicU32,
    ) -> BeatResult {
        let mut input_frame = [0.0f32; FRAME_SAMPLES];
        for slot in input_frame.iter_mut() {
            *slot = self.input_backlog.pop_front().unwrap_or(0.0);
        }

        let raw_dbfs = rms_dbfs(&input_frame);
        let mut meter_db = if muted { SILENCE_DBFS } else { raw_dbfs };
        let mut frame = input_frame.to_vec();
        let mut degraded_notice = false;

        if muted {
            self.gate.reset();
        }

        let chain = self.chain.clone();
        for link in chain.iter().filter(|link| link.enabled) {
            match link.node {
                ProcessingNode::NoiseGate => {
                    if muted {
                        self.gate.reset();
                        frame.fill(0.0);
                        meter_db = SILENCE_DBFS;
                    } else {
                        self.gate.process_frame(&mut frame, threshold_db);
                        meter_db = rms_dbfs(&frame);
                    }
                }
                ProcessingNode::Normalizer => {
                    self.normalizer.process_frame(&mut frame);
                }
                ProcessingNode::Denoise => {
                    let beat = self.pipeline.process_beat(&frame);
                    frame = beat.frame;
                    degraded_notice = beat.degraded_notice;
                }
            }
        }
        if muted {
            meter_db = SILENCE_DBFS;
        }
        store_meter_db(meter, meter_db);

        if muted {
            return BeatResult {
                frame: None,
                degraded_notice,
            };
        }

        let frame = f32_frame_to_audio_frame(&frame);
        BeatResult {
            frame: Some(frame),
            degraded_notice,
        }
    }

    /// 输入积压长度（测试用）。
    pub fn input_backlog_len(&self) -> usize {
        self.input_backlog.len()
    }

    /// 噪声门限（测试用）。
    pub fn gate(&self) -> &NoiseGate {
        &self.gate
    }

    /// 降噪管线是否已降级（测试用）。
    pub fn is_degraded(&self) -> bool {
        self.pipeline.is_degraded()
    }
}

/// 采集处理线程配置。
///
/// `muted` / `threshold_db` / `meter_db` 由会话层（4.5）提供并共享；线程每拍读取
/// 前两者、写入 `meter_db`（f32 位模式）。
pub struct MicWorkerConfig {
    /// 采集设备原生采样率（用于初始化 设备率→48kHz 重采样器）。
    pub sample_rate: u32,
    /// 本机静音原子量（真 = 静音，丢弃输出帧并重置门限）。
    pub muted: Arc<AtomicBool>,
    /// 门限原子量（整数 dBFS，默认 [`DEFAULT_THRESHOLD_DB`]）。
    pub threshold_db: Arc<AtomicI32>,
    /// 电平表原子量（每帧 dBFS 的 f32 位模式）。
    pub meter_db: Arc<AtomicU32>,
    /// 发往 LiveKit 发送任务的容量 10 有界通道。
    pub frame_tx: tokio::sync::mpsc::Sender<AudioFrame<'static>>,
    /// 处理链顺序与启用状态。
    pub chain: Vec<ChainNode>,
    /// 一次性“降噪不可用”通知回调（仅调用一次）。
    pub on_degraded: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl MicWorkerConfig {
    /// 以默认门限（-45 dBFS）、未静音、默认电平与默认链路创建配置。
    pub fn new(
        sample_rate: u32,
        frame_tx: tokio::sync::mpsc::Sender<AudioFrame<'static>>,
    ) -> MicWorkerConfig {
        MicWorkerConfig {
            sample_rate,
            muted: Arc::new(AtomicBool::new(false)),
            threshold_db: Arc::new(AtomicI32::new(DEFAULT_THRESHOLD_DB)),
            meter_db: Arc::new(AtomicU32::new(SILENCE_DBFS.to_bits())),
            frame_tx,
            chain: default_chain(),
            on_degraded: None,
        }
    }
}

/// 采集处理线程句柄。停止后线程退出、GigaEdge 上下文在其所属线程销毁。
pub struct MicWorker {
    stop_tx: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
    dropped_frames: Arc<AtomicU64>,
    degraded: Arc<AtomicBool>,
}

impl MicWorker {
    /// 因发送队列满/关闭而丢弃的帧数。
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }

    /// 是否已经发生过降级（降噪不可用）。
    pub fn is_degraded(&self) -> bool {
        self.degraded.load(Ordering::Relaxed)
    }

    /// 发送停止信号并等待线程 join；返回从发信号到 join 完成的耗时。
    /// 线程在节拍等待中用带超时的接收阻塞，停止信号到达即刻唤醒（≤20ms 响应）。
    pub fn stop(mut self) -> Duration {
        let started = Instant::now();
        self.stop_inner();
        started.elapsed()
    }

    fn stop_inner(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for MicWorker {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// 时钟抽象：真实线程用 [`Instant`]，测试用假时钟按步进推进。
trait WorkerClock {
    fn now(&self) -> Instant;
    /// 等待到 `deadline`；若等待期间收到停止信号或停止信号已到达，返回 true。
    fn wait_until(&mut self, deadline: Instant, stop_rx: &Receiver<()>) -> bool;
}

/// 真实时钟：用 `recv_timeout` 在节拍等待中阻塞，停止信号到达立即唤醒。
struct RealClock;

impl WorkerClock for RealClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait_until(&mut self, deadline: Instant, stop_rx: &Receiver<()>) -> bool {
        let now = Instant::now();
        if now >= deadline {
            // 已经超过截止时间：非阻塞检查停止信号，不额外等待。
            return match stop_rx.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => true,
                Err(TryRecvError::Empty) => false,
            };
        }
        match stop_rx.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => true,
            Err(RecvTimeoutError::Timeout) => false,
        }
    }
}

/// 采集处理线程主函数（与具体时钟、管线创建方式解耦，便于测试）。
fn run_worker<C: WorkerClock, F: FnOnce() -> DenoisePipeline>(
    capture_rx: Receiver<Vec<f32>>,
    stop_rx: Receiver<()>,
    config: MicWorkerConfig,
    pipeline_factory: F,
    mut clock: C,
    dropped_frames: Arc<AtomicU64>,
    degraded_flag: Arc<AtomicBool>,
) {
    // 管线（含 GigaEdge 上下文）必须在工作线程内创建、使用并销毁。
    let pipeline = pipeline_factory();
    let mut processor = MicProcessor::new_with_chain(config.sample_rate, pipeline, config.chain);
    let mut on_degraded = config.on_degraded;
    let mut next_deadline = clock.now() + BEAT_INTERVAL;

    loop {
        if clock.wait_until(next_deadline, &stop_rx) {
            break;
        }

        // 排空采集回调送入的块（通道容量 8，不会无限积压）。
        loop {
            match capture_rx.try_recv() {
                Ok(block) => processor.push_device_block(&block),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }

        let muted = config.muted.load(Ordering::Relaxed);
        let threshold_db = config.threshold_db.load(Ordering::Relaxed) as f32;
        let outcome = processor.process_beat(muted, threshold_db, &config.meter_db);

        if outcome.degraded_notice {
            degraded_flag.store(true, Ordering::Relaxed);
            if let Some(callback) = on_degraded.take() {
                callback();
            }
        }

        if let Some(frame) = outcome.frame {
            match config.frame_tx.try_send(frame) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) | Err(TrySendError::Closed(_)) => {
                    dropped_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        // 维持 20ms 截止时间；若处理落后超过一拍则重置节拍避免补拍突发。
        next_deadline += BEAT_INTERVAL;
        let now = clock.now();
        if now >= next_deadline + BEAT_INTERVAL {
            next_deadline = now + BEAT_INTERVAL;
        }
    }
}

/// 启动采集处理线程（默认在会话线程中调用；`capture_rx` 为采集回调通道接收端）。
///
/// GigaEdge 在工作线程内以默认配置打开，失败时自动降级直通并触发一次
/// `config.on_degraded`。返回句柄用于读取丢帧计数与停止线程（join）。
pub fn spawn_mic_worker(capture_rx: Receiver<Vec<f32>>, config: MicWorkerConfig) -> MicWorker {
    let denoise_enabled = config
        .chain
        .iter()
        .any(|link| link.node == ProcessingNode::Denoise && link.enabled);
    spawn_mic_worker_with_factory(capture_rx, config, move || {
        if denoise_enabled {
            DenoisePipeline::open_default()
        } else {
            DenoisePipeline::passthrough()
        }
    })
}

/// 同 [`spawn_mic_worker`]，但允许注入管线创建函数（测试用桩/假时钟场景）。
fn spawn_mic_worker_with_factory<F>(
    capture_rx: Receiver<Vec<f32>>,
    config: MicWorkerConfig,
    pipeline_factory: F,
) -> MicWorker
where
    F: FnOnce() -> DenoisePipeline + Send + 'static,
{
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let dropped_frames = Arc::new(AtomicU64::new(0));
    let degraded = Arc::new(AtomicBool::new(false));
    let dropped_thread = dropped_frames.clone();
    let degraded_thread = degraded.clone();
    let join = std::thread::Builder::new()
        .name("nbspeak mic".to_string())
        .spawn(move || {
            run_worker(
                capture_rx,
                stop_rx,
                config,
                pipeline_factory,
                RealClock,
                dropped_thread,
                degraded_thread,
            );
        })
        .expect("创建麦克风处理线程失败");
    MicWorker {
        stop_tx: Some(stop_tx),
        join: Some(join),
        dropped_frames,
        degraded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THRESHOLD: f32 = -40.0;
    const FRAME: usize = FRAME_SAMPLES;

    /// 构造 RMS 恰好为 `target_dbfs` 的正弦帧（正弦 RMS = 峰值/√2）。
    fn frame_at_dbfs(target_dbfs: f32, len: usize) -> Vec<f32> {
        let peak = 10f32.powf(target_dbfs / 20.0) * std::f32::consts::SQRT_2;
        (0..len)
            .map(|i| peak * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin())
            .collect()
    }

    #[test]
    fn rms_of_silence_is_minus_120() {
        let frame = vec![0.0f32; FRAME];
        assert_eq!(rms_dbfs(&frame), SILENCE_DBFS);
    }

    #[test]
    fn rms_of_known_amplitude_is_accurate() {
        // 满幅正弦 RMS = 幅值/√2 → -3.01 dBFS
        let frame: Vec<f32> = (0..FRAME)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48000.0).sin())
            .collect();
        let dbfs = rms_dbfs(&frame);
        assert!((dbfs - (-3.01)).abs() < 0.2, "实际 {dbfs}");
    }

    #[test]
    fn continuous_gate_passes_above_and_attenuates_below_threshold() {
        let mut gate = NoiseGate::new();
        let mut loud = frame_at_dbfs(-30.0, FRAME);
        let loud_input = loud.clone();
        gate.process_frame(&mut loud, THRESHOLD);
        assert!(
            loud[100..]
                .iter()
                .zip(loud_input[100..].iter())
                .all(|(a, b)| (a - b).abs() < 1e-6),
            "门限以上应原样放行（仅起始极短包络建立被平滑）"
        );

        let mut gate = NoiseGate::new();
        let mut quiet = frame_at_dbfs(-50.0, FRAME);
        let quiet_input = quiet.clone();
        gate.process_frame(&mut quiet, THRESHOLD);
        let in_energy: f64 = quiet_input.iter().map(|s| (*s as f64).powi(2)).sum();
        let out_energy: f64 = quiet.iter().map(|s| (*s as f64).powi(2)).sum();
        assert!(
            out_energy < in_energy * 0.05,
            "门限以下应被明显压低：in={in_energy}, out={out_energy}"
        );
    }

    #[test]
    fn agc_disabled_keeps_original_frame_level() {
        let mut processor = MicProcessor::new(48_000, DenoisePipeline::degraded());
        let meter = AtomicU32::new(SILENCE_DBFS.to_bits());
        let input = vec![0.05f32; FRAME];
        processor.push_device_block(&input);
        let result = processor.process_beat(false, -40.0, &meter);
        let frame = result.frame.expect("达到门限应发送帧");
        let expected = (0.05f32 * 32_767.0).round() as i16;
        assert!(
            frame.data.iter().all(|s| *s == expected),
            "关闭 AGC 时应保持原始采样"
        );
    }

    #[test]
    fn meter_shows_post_threshold_value() {
        let mut processor = MicProcessor::new(48_000, DenoisePipeline::degraded());
        let meter = AtomicU32::new(SILENCE_DBFS.to_bits());
        let quiet = frame_at_dbfs(-50.0, FRAME);
        processor.push_device_block(&quiet);
        let result = processor.process_beat(false, -40.0, &meter);
        assert!(result.frame.is_some());
        assert!(
            load_meter_db(&meter) < -60.0,
            "低于门限被压低时，电平应明显下降"
        );

        let loud = frame_at_dbfs(-30.0, FRAME);
        processor.push_device_block(&loud);
        let result = processor.process_beat(false, -40.0, &meter);
        assert!(result.frame.is_some());
        let measured = load_meter_db(&meter);
        assert!(
            (measured - (-30.0)).abs() < 0.3,
            "高于门限放行时电平应为实际帧电平，实际 {measured}"
        );

        // 本地静音时电平同样归零/静音
        processor.push_device_block(&loud);
        processor.process_beat(true, -40.0, &meter);
        assert_eq!(load_meter_db(&meter), SILENCE_DBFS);
    }

}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    /// 可注入的测试桩回复。
    enum StubReply {
        /// 返回指定输出采样（长度可任意，用于测试变长/跨帧/超限）。
        Samples(Vec<f32>),
        /// 返回处理错误，触发降级。
        Error(GigaEdgeError),
    }

    /// 记录调用次数与输入长度的降噪桩。
    struct StubBackend {
        replies: VecDeque<StubReply>,
        calls: Arc<AtomicUsize>,
        input_lengths: Arc<Mutex<Vec<usize>>>,
    }

    impl DenoiseBackend for StubBackend {
        fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<usize, GigaEdgeError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.input_lengths.lock().unwrap().push(input.len());
            match self
                .replies
                .pop_front()
                .unwrap_or(StubReply::Samples(Vec::new()))
            {
                StubReply::Samples(samples) => {
                    let n = samples.len().min(output.len());
                    output[..n].copy_from_slice(&samples[..n]);
                    // 故意返回原始长度：若超过容量，管线应按 Overflow 降级而不是越界写。
                    Ok(samples.len())
                }
                StubReply::Error(err) => Err(err),
            }
        }
    }

    fn stub_pipeline(
        replies: Vec<StubReply>,
    ) -> (
        DenoisePipeline,
        Arc<AtomicUsize>,
        Arc<Mutex<Vec<usize>>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let input_lengths = Arc::new(Mutex::new(Vec::new()));
        let backend = StubBackend {
            replies: replies.into(),
            calls: calls.clone(),
            input_lengths: input_lengths.clone(),
        };
        (
            DenoisePipeline::from_backend(Box::new(backend)),
            calls,
            input_lengths,
        )
    }

    #[test]
    fn gigaedge_pipeline_feeds_sdk_in_768_multiples_and_reassembles_output() {
        // 第一次喂入返回 1440 采样（跨 960 帧边界），之后无输出。
        let (mut pipeline, calls, input_lengths) =
            stub_pipeline(vec![StubReply::Samples(vec![1.0; 1440])]);

        // 第 1 拍：960 输入 → 喂 768、余 192；输出 1440 → 帧取 960，剩 480。
        let out1 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(out1.frame.len(), FRAME_SAMPLES);
        assert!(out1.frame.iter().all(|&s| s == 1.0), "第一帧应全为 SDK 输出");
        assert_eq!(pipeline.output_fifo_len(), 480, "剩余 480 采样留给下一帧");
        assert_eq!(pipeline.input_remainder_len(), 192);

        // 第 2 拍：余 192 + 960 = 1152 → 喂 768、余 384；输出 0 → 480 旧输出 + 480 补零。
        let out2 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(out2.frame.len(), FRAME_SAMPLES);
        assert!(out2.frame[..480].iter().all(|&s| s == 1.0));
        assert!(out2.frame[480..].iter().all(|&s| s == 0.0));
        assert_eq!(pipeline.output_fifo_len(), 0);
        assert_eq!(pipeline.input_remainder_len(), 384);

        // 第 3 拍：余 384 + 960 = 1344 → 喂 768、余 576；无输出 → 全零补帧。
        let out3 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert!(out3.frame.iter().all(|&s| s == 0.0), "启动/断供阶段补零静音帧");
        assert_eq!(pipeline.input_remainder_len(), 576);

        // 第 4 拍：余 576 + 960 = 1536 → 恰好一次喂 1536（768 的倍数）。
        let _out4 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(pipeline.input_remainder_len(), 0);

        let lengths = input_lengths.lock().unwrap().clone();
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert_eq!(lengths, vec![768, 768, 768, 1536]);
        assert!(
            lengths.iter().all(|len| len % SDK_BLOCK_SAMPLES == 0),
            "每次喂给 SDK 的输入必须是 768 的倍数：{lengths:?}"
        );
        assert!(
            pipeline.input_remainder_len() < SDK_BLOCK_SAMPLES,
            "输入余数必须有界（<768）"
        );
    }

    #[test]
    fn gigaedge_pipeline_caps_output_fifo_at_80ms_and_drops_oldest() {
        // 第 1 次输出 3840 个可区分采样（0.0,1.0,...）；第 2 次输出 1152 个
        // （10000..11152）；第 3 次无输出。
        let (mut pipeline, _calls, _lengths) = stub_pipeline(vec![
            StubReply::Samples((0..3840).map(|i| i as f32).collect()),
            StubReply::Samples((10000..11152).map(|i| i as f32).collect()),
        ]);

        let out1 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(out1.frame[0], 0.0);
        assert_eq!(out1.frame[959], 959.0);
        assert_eq!(pipeline.output_fifo_len(), 2880);

        // 第 2 拍追加 1152 后为 4032 > 3840：从队首丢最旧 192 个（960..1151），
        // 因此当前帧从 1152 开始。
        let out2 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(out2.frame[0], 1152.0, "超 80ms 时必须丢弃最旧的 192 个采样");
        assert_eq!(out2.frame[959], 2111.0);
        assert_eq!(
            pipeline.output_fifo_len(),
            OUTPUT_FIFO_LIMIT_SAMPLES - FRAME_SAMPLES,
            "FIFO 上限为 80ms（3840），取出一帧后剩 2880"
        );

        // 第 3 拍继续从 FIFO 取出：剩余中最早的采样是 2112。
        let out3 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert_eq!(out3.frame[0], 2112.0);
        assert_eq!(out3.frame[959], 3071.0);
        assert_eq!(pipeline.output_fifo_len(), 1920);
    }

    #[test]
    fn gigaedge_pipeline_error_degrades_same_and_following_beats_to_passthrough() {
        let (mut pipeline, calls, _lengths) = stub_pipeline(vec![
            StubReply::Samples(vec![0.5; 768]),
            StubReply::Error(GigaEdgeError::Process),
            StubReply::Samples(vec![0.7; 768]), // 降级后不应再被调用
        ]);

        let out1 = pipeline.process_beat(&vec![0.1; FRAME_SAMPLES]);
        assert!(!out1.just_degraded);
        assert!(!out1.degraded_notice);
        assert!(!pipeline.is_degraded());
        assert_eq!(out1.frame[0], 0.5);

        // 第 2 拍处理出错：当拍立即用当前输入帧直通。
        let out2 = pipeline.process_beat(&vec![0.2; FRAME_SAMPLES]);
        assert!(out2.just_degraded, "出错当拍必须标记降级");
        assert!(out2.degraded_notice, "首次降级必须发出一次性通知");
        assert!(pipeline.is_degraded());
        assert_eq!(out2.frame.len(), FRAME_SAMPLES);
        assert!(
            out2.frame.iter().all(|&s| s == 0.2),
            "出错当拍必须逐采样等于当前输入"
        );
        assert_eq!(pipeline.output_fifo_len(), 0, "降级时必须丢弃旧降噪输出 FIFO");
        assert_eq!(pipeline.input_remainder_len(), 0);
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        // 后续拍：持续输入直通，不再调用后端，不再重复通知。
        let mut notices = 1; // 第 2 拍的 degraded_notice
        for value in [0.3f32, 0.4, 0.5] {
            let out = pipeline.process_beat(&vec![value; FRAME_SAMPLES]);
            assert!(!out.just_degraded);
            assert!(!out.degraded_notice, "降级通知只能发送一次");
            notices += usize::from(out.degraded_notice);
            assert_eq!(out.frame.len(), FRAME_SAMPLES);
            assert!(out.frame.iter().all(|&s| s == value), "后续拍持续直通");
        }
        assert_eq!(notices, 1);
        assert_eq!(calls.load(Ordering::Relaxed), 2, "降级后不得再调用 SDK");
        assert!(!pipeline.take_degraded_notice(), "通知标志不得重复");
    }

    #[test]
    fn gigaedge_pipeline_init_failure_is_passthrough_with_single_notice() {
        let mut pipeline = DenoisePipeline::degraded();
        assert!(pipeline.is_degraded());

        let out1 = pipeline.process_beat(&vec![0.25; FRAME_SAMPLES]);
        assert!(out1.degraded_notice, "初始化失败后的首拍发出一次通知");
        assert!(!out1.just_degraded);
        assert_eq!(out1.frame.len(), FRAME_SAMPLES);
        assert!(out1.frame.iter().all(|&s| s == 0.25));

        let out2 = pipeline.process_beat(&vec![0.5; FRAME_SAMPLES]);
        assert!(!out2.degraded_notice, "初始化失败通知只发送一次");
        assert!(out2.frame.iter().all(|&s| s == 0.5));
        assert!(!pipeline.take_degraded_notice());
    }

    #[test]
    fn denoise_runs_before_noise_gate_in_default_chain() {
        struct CaptureBackend {
            inputs: Arc<Mutex<Vec<Vec<f32>>>>,
        }
        impl DenoiseBackend for CaptureBackend {
            fn process(
                &mut self,
                input: &[f32],
                _output: &mut [f32],
            ) -> Result<usize, GigaEdgeError> {
                self.inputs.lock().unwrap().push(input.to_vec());
                Ok(0)
            }
        }
        let inputs = Arc::new(Mutex::new(Vec::<Vec<f32>>::new()));
        let pipeline = DenoisePipeline::from_backend(Box::new(CaptureBackend {
            inputs: Arc::clone(&inputs),
        }));
        let mut processor = MicProcessor::new(48_000, pipeline);
        let meter = AtomicU32::new(0);
        let quiet = vec![0.001f32; FRAME_SAMPLES]; // 约 -60 dBFS，低于 -40 门限

        processor.push_device_block(&quiet);
        let result = processor.process_beat(false, -40.0, &meter);
        let frame = result.frame.expect("未静音时每拍都有帧");
        assert!(frame.data.iter().all(|&s| s == 0));
        assert!(load_meter_db(&meter) < -60.0);
        {
            let captured = inputs.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert!(
                captured[0].iter().all(|&s| (s - 0.001).abs() < 1e-6),
                "降噪先于门限：安静输入应原样进入降噪管线，再由门限压低输出"
            );
        }

        // 高于门限的帧同样先进入降噪管线
        let loud = vec![0.05f32; FRAME_SAMPLES]; // 约 -26 dBFS
        processor.push_device_block(&loud);
        let _ = processor.process_beat(false, -40.0, &meter);
        let captured = inputs.lock().unwrap();
        assert!(
            captured
                .iter()
                .skip(1)
                .any(|block| block.iter().any(|&s| s != 0.0)),
            "达标帧应保留采样并进入降噪管线"
        );
    }

    #[test]
    fn gigaedge_pipeline_real_model_startup_silence_then_continuous_frames() {
        let mut pipeline = DenoisePipeline::open_default();
        assert!(
            !pipeline.is_degraded(),
            "真实 quality48 模型初始化必须成功（build.rs 应把模型复制到测试可执行文件旁）"
        );

        // 非静音输入（440 Hz 正弦，幅值 0.2），便于区分启动静音帧与处理后输出。
        let input: Vec<f32> = (0..FRAME_SAMPLES)
            .map(|i| {
                0.2 * (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin()
            })
            .collect();

        let mut startup_silent_beats = 0usize;
        let mut first_signal_beat: Option<usize> = None;
        let mut gaps_after_start = 0usize;
        let mut signal_beats_after_start = 0usize;
        let mut differs_from_input = false;

        for beat in 0..40 {
            let out = pipeline.process_beat(&input);
            assert_eq!(out.frame.len(), FRAME_SAMPLES, "第 {beat} 拍必须恰好 960 采样");
            assert!(
                out.frame.iter().all(|s| s.is_finite()),
                "第 {beat} 拍输出必须是有限数值"
            );
            assert!(!out.just_degraded && !out.degraded_notice, "真实模型不应降级");

            let has_signal = out.frame.iter().any(|s| s.abs() > 1e-4);
            if first_signal_beat.is_none() {
                if has_signal {
                    first_signal_beat = Some(beat);
                } else {
                    startup_silent_beats += 1;
                    assert!(
                        out.frame.iter().all(|&s| s == 0.0),
                        "启动阶段（模型累积中）必须输出全零静音帧，第 {beat} 拍"
                    );
                }
            } else if has_signal {
                signal_beats_after_start += 1;
                if out
                    .frame
                    .iter()
                    .zip(input.iter())
                    .any(|(a, b)| (a - b).abs() > 1e-3)
                {
                    differs_from_input = true;
                }
            } else {
                gaps_after_start += 1;
            }
        }

        assert!(
            startup_silent_beats >= 1,
            "真实模型启动阶段应至少有 1 拍全零静音帧"
        );
        assert!(
            first_signal_beat.is_some(),
            "真实模型应在 40 拍内产生输出"
        );
        assert_eq!(
            gaps_after_start, 0,
            "模型开始输出后应每拍连续有信号，不出现时间空档"
        );
        assert!(
            signal_beats_after_start >= 20,
            "启动后应持续产出（实际 {signal_beats_after_start} 拍）"
        );
        assert!(
            differs_from_input,
            "发布内容应来自 SDK 处理后的音频而非原始输入"
        );
        eprintln!(
            "真实模型：启动静音 {startup_silent_beats} 拍，首次有信号第 {:?} 拍，之后有信号 {signal_beats_after_start} 拍",
            first_signal_beat
        );
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// 仅保留降噪（桩）与门限，关闭归一化以便验证直通采样值。
    fn chain_without_normalizer() -> Vec<ChainNode> {
        vec![
            ChainNode::new(ProcessingNode::Denoise, true),
            ChainNode::new(ProcessingNode::NoiseGate, true),
            ChainNode::new(ProcessingNode::Normalizer, false),
        ]
    }

    /// 退出时置位标志的直通后端，用于验证停止已 join 且管线已销毁。
    struct DropFlagBackend {
        finished: Arc<AtomicBool>,
    }

    impl DenoiseBackend for DropFlagBackend {
        fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<usize, GigaEdgeError> {
            let n = input.len().min(output.len());
            output[..n].copy_from_slice(&input[..n]);
            Ok(n)
        }
    }

    impl Drop for DropFlagBackend {
        fn drop(&mut self) {
            self.finished.store(true, Ordering::SeqCst);
        }
    }

    /// 假时钟：每拍由测试发送步进信号推进 20ms，并统计进入等待次数作为拍完成握手。
    struct FakeClock {
        base: Instant,
        now_ms: u64,
        step_rx: Receiver<()>,
        waits: Arc<AtomicUsize>,
    }

    impl FakeClock {
        fn new() -> (FakeClock, Sender<()>, Arc<AtomicUsize>) {
            let (step_tx, step_rx) = std::sync::mpsc::channel::<()>();
            let waits = Arc::new(AtomicUsize::new(0));
            (
                FakeClock {
                    base: Instant::now(),
                    now_ms: 0,
                    step_rx,
                    waits: waits.clone(),
                },
                step_tx,
                waits,
            )
        }
    }

    impl WorkerClock for FakeClock {
        fn now(&self) -> Instant {
            self.base + Duration::from_millis(self.now_ms)
        }

        fn wait_until(&mut self, deadline: Instant, stop_rx: &Receiver<()>) -> bool {
            // 进入等待即表示上一拍处理完成（供测试握手）。
            self.waits.fetch_add(1, Ordering::SeqCst);
            loop {
                match stop_rx.try_recv() {
                    Ok(()) | Err(TryRecvError::Disconnected) => return true,
                    Err(TryRecvError::Empty) => {}
                }
                match self.step_rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(()) => {
                        match stop_rx.try_recv() {
                            Ok(()) | Err(TryRecvError::Disconnected) => return true,
                            Err(TryRecvError::Empty) => {}
                        }
                        let dl = deadline.saturating_duration_since(self.base).as_millis() as u64;
                        if dl > self.now_ms {
                            self.now_ms = dl;
                        }
                        return false;
                    }
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return true,
                }
            }
        }
    }

    fn wait_for(mut condition: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "等待超时：{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn mic_worker_fake_clock_produces_960_sample_frames_for_five_beats() {
        let (capture_tx, capture_rx) =
            std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (clock, step_tx, waits) = FakeClock::new();
        let config = MicWorkerConfig::new(48_000, frame_tx);
        let dropped = Arc::new(AtomicU64::new(0));
        let degraded = Arc::new(AtomicBool::new(false));
        let dropped_thread = dropped.clone();
        let degraded_thread = degraded.clone();
        let join = std::thread::spawn(move || {
            run_worker(
                capture_rx,
                stop_rx,
                config,
                DenoisePipeline::degraded,
                clock,
                dropped_thread,
                degraded_thread,
            );
        });

        wait_for(|| waits.load(Ordering::SeqCst) >= 1, "工作线程进入首拍等待");
        for beat in 0..5usize {
            capture_tx.send(vec![0.25f32; FRAME_SAMPLES]).unwrap();
            step_tx.send(()).unwrap();
            wait_for(
                || waits.load(Ordering::SeqCst) >= beat + 2,
                "当前拍处理完成并进入下一拍等待",
            );
            let frame = frame_rx.try_recv().expect("每拍应产出一帧");
            assert_eq!(frame.data.len(), FRAME_SAMPLES, "第 {beat} 拍恰好 960 采样");
            assert_eq!(frame.sample_rate, 48_000);
            assert_eq!(frame.num_channels, 1);
            assert_eq!(frame.samples_per_channel, FRAME_SAMPLES as u32);
            let expected = (0.25f32 * 32767.0).round() as i16;
            assert!(
                frame.data.iter().all(|&s| s == expected),
                "第 {beat} 拍应为输入直通内容"
            );
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 0);

        stop_tx.send(()).unwrap();
        join.join().expect("工作线程应正常退出");
    }

    #[test]
    fn mic_worker_full_frame_queue_drops_without_blocking() {
        let (capture_tx, capture_rx) =
            std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (clock, step_tx, waits) = FakeClock::new();
        let config = MicWorkerConfig::new(48_000, frame_tx);
        let dropped = Arc::new(AtomicU64::new(0));
        let degraded = Arc::new(AtomicBool::new(false));
        let dropped_thread = dropped.clone();
        let degraded_thread = degraded.clone();
        let join = std::thread::spawn(move || {
            run_worker(
                capture_rx,
                stop_rx,
                config,
                DenoisePipeline::degraded,
                clock,
                dropped_thread,
                degraded_thread,
            );
        });

        wait_for(|| waits.load(Ordering::SeqCst) >= 1, "工作线程进入首拍等待");
        // 发送方不取帧：先填满容量 10 的队列。
        for beat in 0..FRAME_QUEUE_CAPACITY {
            capture_tx.send(vec![0.2f32; FRAME_SAMPLES]).unwrap();
            step_tx.send(()).unwrap();
            wait_for(
                || waits.load(Ordering::SeqCst) >= beat + 2,
                "满队列前每拍正常处理",
            );
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 0);

        // 额外 3 拍：队列已满（10 帧），必须 try_send 丢弃并继续推进（不阻塞处理线程）。
        for extra in 0..3usize {
            let beat = FRAME_QUEUE_CAPACITY + extra;
            capture_tx.send(vec![0.2f32; FRAME_SAMPLES]).unwrap();
            step_tx.send(()).unwrap();
            wait_for(
                || dropped.load(Ordering::Relaxed) >= (extra + 1) as u64,
                "队列满时当前帧应被丢弃并计数",
            );
            wait_for(
                || waits.load(Ordering::SeqCst) >= beat + 2,
                "丢帧后处理线程继续下一拍（不阻塞）",
            );
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 3);

        // 取出的应恰好是前 10 拍放行的帧，后续 3 拍已被丢弃。
        let mut queued = 0usize;
        while let Ok(frame) = frame_rx.try_recv() {
            assert_eq!(frame.data.len(), FRAME_SAMPLES);
            queued += 1;
        }
        assert_eq!(queued, FRAME_QUEUE_CAPACITY);
        assert!(degraded.load(Ordering::Relaxed), "直通桩管线首拍会标记降级状态");

        stop_tx.send(()).unwrap();
        join.join().expect("工作线程应正常退出");
    }

    #[test]
    fn mic_worker_trims_input_backlog_over_200ms() {
        let mut processor = MicProcessor::new_with_chain(
            48_000,
            DenoisePipeline::degraded(),
            chain_without_normalizer(),
        );
        // 12000 采样 = 250ms；超过 200ms（9600）应丢弃最旧 2400 采样。
        let ramp: Vec<f32> = (0..12_000)
            .map(|i| (i as f32 / 12_001.0) - 0.5)
            .collect();
        processor.push_device_block(&ramp);
        assert_eq!(
            processor.input_backlog_len(),
            INPUT_BACKLOG_LIMIT_SAMPLES,
            "输入积压必须裁剪到 200ms（9600 采样）"
        );

        let meter = AtomicU32::new(0);
        let result = processor.process_beat(false, -100.0, &meter);
        let frame = result.frame.expect("未静音时应有帧");
        assert_eq!(frame.data.len(), FRAME_SAMPLES);
        let expected: Vec<i16> = ramp[2400..3360]
            .iter()
            .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect();
        assert_eq!(
            frame.data.as_ref(),
            expected.as_slice(),
            "必须丢弃最旧 2400 采样，保留最近 200ms 后从当前最旧处开始取帧"
        );

        let db = load_meter_db(&meter);
        assert!(
            db.is_finite() && db > -40.0 && db <= 0.0,
            "电平表应写入当前帧 dBFS，实际 {db}"
        );
    }

    #[test]
    fn mic_worker_muted_produces_no_frames_and_unmute_resumes_immediately() {
        let (capture_tx, capture_rx) =
            std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let (clock, step_tx, waits) = FakeClock::new();
        let mut config = MicWorkerConfig::new(48_000, frame_tx);
        config.chain = chain_without_normalizer();
        let muted = config.muted.clone();
        muted.store(true, Ordering::SeqCst);
        let dropped = Arc::new(AtomicU64::new(0));
        let degraded = Arc::new(AtomicBool::new(false));
        let dropped_thread = dropped.clone();
        let degraded_thread = degraded.clone();
        let join = std::thread::spawn(move || {
            run_worker(
                capture_rx,
                stop_rx,
                config,
                DenoisePipeline::degraded,
                clock,
                dropped_thread,
                degraded_thread,
            );
        });

        wait_for(|| waits.load(Ordering::SeqCst) >= 1, "工作线程进入首拍等待");
        // 静音期间输入很响：仍继续处理，但不得产生任何待发送帧。
        for beat in 0..5usize {
            capture_tx.send(vec![0.4f32; FRAME_SAMPLES]).unwrap();
            step_tx.send(()).unwrap();
            wait_for(
                || waits.load(Ordering::SeqCst) >= beat + 2,
                "静音拍仍继续处理",
            );
            assert!(
                frame_rx.try_recv().is_err(),
                "静音期间不得产生任何待发送帧（第 {beat} 拍）"
            );
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 0);

        // 取消静音后的下一拍立即恢复：响亮输入达到门限，直接放行。
        muted.store(false, Ordering::SeqCst);
        capture_tx.send(vec![0.4f32; FRAME_SAMPLES]).unwrap();
        step_tx.send(()).unwrap();
        wait_for(|| waits.load(Ordering::SeqCst) >= 7, "取消静音后下一拍处理完成");
        let frame = frame_rx.try_recv().expect("取消静音后下一拍应立即恢复发送");
        assert_eq!(frame.data.len(), FRAME_SAMPLES);
        let expected = (0.4f32 * 32767.0).round() as i16;
        assert!(
            frame.data.iter().all(|&s| s == expected),
            "取消静音后达标帧应立即原样放行"
        );

        stop_tx.send(()).unwrap();
        join.join().expect("工作线程应正常退出");
    }

    #[test]
    fn mic_worker_muted_resets_gate_and_low_level_unmute_sends_silence() {
        let mut processor = MicProcessor::new_with_chain(
            48_000,
            DenoisePipeline::degraded(),
            chain_without_normalizer(),
        );
        let meter = AtomicU32::new(0);

        // 响亮输入通过门限。
        processor.push_device_block(&vec![0.5f32; FRAME_SAMPLES]);
        let loud = processor.process_beat(false, -40.0, &meter);
        assert!(loud.frame.is_some());

        // 静音拍：即使安静也丢弃输出帧，门限状态重置。
        processor.push_device_block(&vec![0.001f32; FRAME_SAMPLES]);
        let muted = processor.process_beat(true, -40.0, &meter);
        assert!(muted.frame.is_none(), "静音时丢弃输出帧（连静音帧也不发）");

        // 取消静音但当前帧低于门限：立即恢复门限规则 → 发送全零静音帧。
        processor.push_device_block(&vec![0.001f32; FRAME_SAMPLES]);
        let quiet = processor.process_beat(false, -40.0, &meter);
        let frame = quiet.frame.expect("取消静音后恢复发送静音帧");
        assert!(frame.data.iter().all(|&s| s == 0), "安静帧不得发送原始噪声");

        // 再来一帧达标：立即放行。
        processor.push_device_block(&vec![0.5f32; FRAME_SAMPLES]);
        let loud2 = processor.process_beat(false, -40.0, &meter);
        let frame = loud2.frame.expect("达标帧应放行");
        let expected = (0.5f32 * 32767.0).round() as i16;
        assert!(frame.data.iter().all(|&s| s == expected));
    }

    #[test]
    fn mic_worker_stop_is_prompt_and_joins_thread() {
        let (capture_tx, capture_rx) =
            std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
        let (frame_tx, _frame_rx) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let finished = Arc::new(AtomicBool::new(false));
        let finished_factory = finished.clone();
        let config = MicWorkerConfig::new(48_000, frame_tx);
        let worker = spawn_mic_worker_with_factory(capture_rx, config, move || {
            DenoisePipeline::from_backend(Box::new(DropFlagBackend {
                finished: finished_factory.clone(),
            }))
        });

        // 跑过至少一拍，确认线程在节拍等待中也能被立即唤醒。
        std::thread::sleep(Duration::from_millis(25));
        let started = Instant::now();
        worker.stop();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(50),
            "停止调用必须尽快返回并 join，实际 {elapsed:?}"
        );
        assert!(
            finished.load(Ordering::SeqCst),
            "停止后线程应已 join 并销毁降噪管线"
        );
        drop(capture_tx);

        // 无通道泄漏/挂起：再次构造并立即停止也应快速返回。
        let (capture_tx2, capture_rx2) =
            std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
        let (frame_tx2, _frame_rx2) = tokio::sync::mpsc::channel(FRAME_QUEUE_CAPACITY);
        let config2 = MicWorkerConfig::new(48_000, frame_tx2);
        let worker2 = spawn_mic_worker_with_factory(capture_rx2, config2, || {
            DenoisePipeline::degraded()
        });
        let started2 = Instant::now();
        worker2.stop();
        assert!(
            started2.elapsed() < Duration::from_millis(50),
            "刚启动的线程也应尽快停止"
        );
        drop(capture_tx2);
    }
}
