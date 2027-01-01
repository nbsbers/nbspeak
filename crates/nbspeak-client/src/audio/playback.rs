//! 远端音频混音与默认输出设备播放适配。
//!
//! 每路有界缓冲 200ms（9600 采样），混合时逐路弹 1 求和并 clamp(-1,1)。
//! 播放侧以 48 kHz 单声道为内部时钟，跨回调相位连续重采样到设备采样率；
//! 关闭时先暂停并 Drop 输出流，再清空混音器。

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use cpal::traits::{DeviceTrait, StreamTrait};
use tokio::sync::mpsc;

use super::limiter::soft_limit_sample;
use super::resample::Resampler;

/// 每路缓冲容量：200ms @ 48 kHz = 9600 采样。
pub const MIX_BUFFER_SAMPLES: usize = 9600;

#[derive(Debug)]
struct MixerSource {
    samples: VecDeque<f32>,
    gain: f32,
}

/// 有界混音器。`K` 为轨道键（会话层使用轨道 SID）。
#[derive(Debug)]
pub struct Mixer<K: Ord> {
    sources: BTreeMap<K, MixerSource>,
    /// 频道事件音效独立通路：不经过语音混音、成员增益或软限幅。
    sfx: VecDeque<f32>,
    capacity: usize,
    master_gain: f32,
}

impl<K: Ord> Mixer<K> {
    /// 创建混音器；`capacity` 为每路缓冲的采样上限。
    pub fn new(capacity: usize) -> Mixer<K> {
        Mixer {
            sources: BTreeMap::new(),
            sfx: VecDeque::new(),
            capacity,
            master_gain: 1.0,
        }
    }

    /// 设置某一路源增益（clamp 到 0.0..=2.0）。
    pub fn set_source_gain(&mut self, key: &K, gain: f32) -> bool {
        let gain = if gain.is_finite() { gain.clamp(0.0, 2.0) } else { 0.0 };
        if let Some(src) = self.sources.get_mut(key) {
            src.gain = gain;
            true
        } else {
            false
        }
    }

    /// 读取某一路源增益。
    pub fn source_gain(&self, key: &K) -> Option<f32> {
        self.sources.get(key).map(|s| s.gain)
    }

    /// 设置整体输出增益（clamp 到 0.0..=1.0）。
    pub fn set_master_gain(&mut self, gain: f32) {
        self.master_gain = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 };
    }

    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }

    /// 每路缓冲容量。
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 当前源数量。
    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// 添加一个源；已存在时返回 false（不重复添加）。
    pub fn add_source(&mut self, key: K) -> bool {
        self.sources
            .insert(
                key,
                MixerSource {
                    samples: VecDeque::with_capacity(self.capacity),
                    gain: 1.0,
                },
            )
            .is_none()
    }

    /// 播放频道事件音效（替换上一段音效），不经过语音链路处理。
    pub fn play_sfx(&mut self, samples: &[f32]) {
        self.sfx.clear();
        self.sfx.extend(samples.iter().copied());
    }

    /// 移除一个源（其缓冲数据不再参与混合）。
    pub fn remove_source(&mut self, key: &K) -> bool {
        self.sources.remove(key).is_some()
    }

    /// 某路的当前缓冲长度（测试用）。
    pub fn buffered(&self, key: &K) -> Option<usize> {
        self.sources.get(key).map(|s| s.samples.len())
    }

    /// 全部源的缓冲采样总数。
    pub fn total_buffered(&self) -> usize {
        self.sources.values().map(|s| s.samples.len()).sum()
    }

    /// 向某路写入采样；超过容量时从队首丢弃多余采样（只影响该路）。
    pub fn push(&mut self, key: &K, samples: &[f32]) {
        let Some(buf) = self.sources.get_mut(key) else {
            return;
        };
        buf.samples.extend(samples.iter().copied());
        if buf.samples.len() > self.capacity {
            let overflow = buf.samples.len() - self.capacity;
            buf.samples.drain(..overflow);
        }
    }

    /// 清空全部源（离开房间/最终断开时）。
    pub fn clear(&mut self) {
        self.sources.clear();
        self.sfx.clear();
    }

    /// 混合 `out.len()` 个采样到 `out`：语音源乘自身增益求和后乘整体增益并软限幅；
    /// 音效独立叠加，不经过软限幅，仅乘整体增益，最终只做输出范围保护。
    pub fn mix_into(&mut self, out: &mut [f32]) {
        for slot in out.iter_mut() {
            let mut sum = 0.0f32;
            for src in self.sources.values_mut() {
                sum += src.samples.pop_front().unwrap_or(0.0) * src.gain;
            }
            let voice = soft_limit_sample(sum * self.master_gain);
            let sfx = self.sfx.pop_front().unwrap_or(0.0) * self.master_gain;
            *slot = (voice + sfx).clamp(-1.0, 1.0);
        }
    }
}

/// 内部混音时钟：固定 48 kHz 单声道。
pub const MIX_RATE: u32 = 48_000;

/// 每次从混音器拉取的输入块长度（20ms @ 48 kHz）。
const PULL_CHUNK_SAMPLES: usize = 960;

/// 播放适配错误（打开设备失败或输出流运行错误）。只用于通知，不终止会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    /// 系统没有可用的默认输出设备。
    NoOutputDevice,
    /// 无法读取默认输出设备配置或配置无效。
    DefaultConfig(String),
    /// 默认输出设备配置的采样格式不受支持。
    UnsupportedSampleFormat(String),
    /// 创建输出流失败。
    BuildStream(String),
    /// 启动输出流失败。
    PlayStream(String),
    /// 输出流运行期间设备报告的错误（由错误回调通道通知）。
    StreamError(String),
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaybackError::NoOutputDevice => write!(f, "没有可用的默认输出设备"),
            PlaybackError::DefaultConfig(msg) => {
                write!(f, "无法读取默认输出设备配置：{msg}")
            }
            PlaybackError::UnsupportedSampleFormat(fmt_name) => {
                write!(f, "默认输出设备采样格式不受支持：{fmt_name}")
            }
            PlaybackError::BuildStream(msg) => write!(f, "创建输出流失败：{msg}"),
            PlaybackError::PlayStream(msg) => write!(f, "启动输出流失败：{msg}"),
            PlaybackError::StreamError(msg) => write!(f, "输出流运行错误：{msg}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

/// 加锁混音器；锁中毒时仍恢复内部状态，避免设备回调 panic。
fn lock_mixer<K: Ord>(mixer: &Mutex<Mixer<K>>) -> MutexGuard<'_, Mixer<K>> {
    match mixer.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 拉取式重采样渲染器：48 kHz 单声道 → 设备采样率（预分配，回调内零分配）。
pub struct OutputRenderer {
    resampler: Resampler,
    mono_scratch: Vec<f32>,
    resampled: Vec<f32>,
    queue: VecDeque<f32>,
}

impl OutputRenderer {
    /// 创建渲染器；`device_rate` 为输出设备采样率（Hz）。
    pub fn new(device_rate: u32) -> OutputRenderer {
        let rate = device_rate.max(1);
        // 一次拉取在升采样时最多产出的样本数，外加余量，确保回调内零分配。
        let expected = (PULL_CHUNK_SAMPLES as u64)
            .saturating_mul(u64::from(rate))
            .div_ceil(u64::from(MIX_RATE))
            .saturating_add(16) as usize;
        let capacity = expected.max(PULL_CHUNK_SAMPLES + 16);
        OutputRenderer {
            resampler: Resampler::new(MIX_RATE, rate),
            mono_scratch: vec![0.0; PULL_CHUNK_SAMPLES],
            resampled: Vec::with_capacity(capacity),
            queue: VecDeque::with_capacity(capacity),
        }
    }

    /// 目标设备采样率（Hz）。
    pub fn device_rate(&self) -> u32 {
        self.resampler.out_rate()
    }

    /// 渲染 `out.len()` 个设备采样（单声道）到 `out`。
    pub fn render_mono<K: Ord>(&mut self, mixer: &mut Mixer<K>, out: &mut [f32]) {
        for slot in out.iter_mut() {
            *slot = self.next_sample(mixer);
        }
    }

    /// 渲染到交错的设备缓冲：单声道样本复制到所有声道。
    ///
    /// 输出缓冲长度按 `channels` 分帧（设备回调保证可整除）。
    pub fn render_interleaved<K: Ord>(
        &mut self,
        mixer: &mut Mixer<K>,
        out: &mut [f32],
        channels: usize,
    ) {
        if channels == 0 {
            return;
        }
        for frame in out.chunks_mut(channels) {
            let sample = self.next_sample(mixer);
            for slot in frame.iter_mut() {
                *slot = sample;
            }
        }
    }

    /// 取下一个设备采样；队列空时从混音器拉取一块并重采样。
    fn next_sample<K: Ord>(&mut self, mixer: &mut Mixer<K>) -> f32 {
        if self.queue.is_empty() {
            self.refill(mixer);
        }
        self.queue.pop_front().unwrap_or(0.0)
    }

    /// 从混音器混合一块 48 kHz 样本并追加重采样结果到队列（不分配）。
    fn refill<K: Ord>(&mut self, mixer: &mut Mixer<K>) {
        mixer.mix_into(&mut self.mono_scratch);
        self.resampled.clear();
        self.resampler
            .process_into(&self.mono_scratch, &mut self.resampled);
        self.queue.extend(self.resampled.drain(..));
    }
}

/// 默认输出设备播放器（设备默认配置；回调只做加锁→混音→重采样→写缓冲）。
/// 设备打开失败通过 `Result` 返回，运行期设备错误通过错误通道通知。
pub struct OutputPlayer<K: Ord + Send + 'static> {
    mixer: Arc<Mutex<Mixer<K>>>,
    stream: Option<cpal::Stream>,
    device_rate: u32,
    channels: u16,
    errors: mpsc::UnboundedReceiver<PlaybackError>,
}

impl<K: Ord + Send + 'static> OutputPlayer<K> {
    /// 打开默认输出设备、按其默认配置创建并启动输出流。
    ///
    /// 失败时返回 [`PlaybackError`]，调用方应显示可读错误并保持房间与麦克风可用。
    pub fn open_default(mixer: Arc<Mutex<Mixer<K>>>) -> Result<OutputPlayer<K>, PlaybackError> {
        Self::open(mixer, None)
    }

    /// 打开指定输出设备（`None`/未找到时回退系统默认），按其默认配置创建并启动输出流。
    pub fn open(
        mixer: Arc<Mutex<Mixer<K>>>,
        device_id: Option<&str>,
    ) -> Result<OutputPlayer<K>, PlaybackError> {
        let device = crate::audio::devices::find_output_device(device_id)
            .ok_or(PlaybackError::NoOutputDevice)?;
        let supported = device
            .default_output_config()
            .map_err(|err| PlaybackError::DefaultConfig(err.to_string()))?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();
        let device_rate = config.sample_rate.0;
        let channels = config.channels;
        if device_rate == 0 || channels == 0 {
            return Err(PlaybackError::DefaultConfig(
                "设备报告了无效的采样率或声道数".into(),
            ));
        }

        let (error_tx, errors) = mpsc::unbounded_channel();
        let mut renderer = OutputRenderer::new(device_rate);
        let stream = match sample_format {
            cpal::SampleFormat::F32 => {
                let mixer_for_cb = Arc::clone(&mixer);
                let channel_count = usize::from(channels);
                device
                    .build_output_stream::<f32, _, _>(
                        &config,
                        move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                            let mut guard = lock_mixer(&mixer_for_cb);
                            renderer.render_interleaved(&mut guard, data, channel_count);
                        },
                        move |err: cpal::StreamError| {
                            let _ = error_tx.send(PlaybackError::StreamError(err.to_string()));
                        },
                        None,
                    )
                    .map_err(|err| PlaybackError::BuildStream(err.to_string()))?
            }
            other => {
                return Err(PlaybackError::UnsupportedSampleFormat(format!(
                    "{other:?}"
                )));
            }
        };

        stream
            .play()
            .map_err(|err| PlaybackError::PlayStream(err.to_string()))?;

        Ok(OutputPlayer {
            mixer,
            stream: Some(stream),
            device_rate,
            channels,
            errors,
        })
    }

    /// 当前输出设备采样率（Hz）。
    pub fn device_rate(&self) -> u32 {
        self.device_rate
    }

    /// 当前输出设备声道数。
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// 共享混音器（会话层用于添加/移除远端源并写入采样）。
    pub fn mixer(&self) -> &Arc<Mutex<Mixer<K>>> {
        &self.mixer
    }

    /// 非阻塞读取一条设备错误通知（供会话循环轮询）。
    pub fn try_recv_error(&mut self) -> Option<PlaybackError> {
        match self.errors.try_recv() {
            Ok(err) => Some(err),
            Err(mpsc::error::TryRecvError::Empty | mpsc::error::TryRecvError::Disconnected) => {
                None
            }
        }
    }

    /// 错误通知接收端（供会话循环 `select!` 等待设备错误）。
    pub fn error_receiver(&mut self) -> &mut mpsc::UnboundedReceiver<PlaybackError> {
        &mut self.errors
    }

    /// 关闭播放：先暂停并 Drop 输出流（停止设备线程），再清空混音器。
    ///
    /// 可重复调用；Drop 也会执行同样的顺序。
    pub fn shutdown(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.pause();
            drop(stream);
        }
        lock_mixer(&self.mixer).clear();
    }
}

impl<K: Ord + Send + 'static> Drop for OutputPlayer<K> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn mixer() -> Mixer<String> {
        Mixer::new(MIX_BUFFER_SAMPLES)
    }

    #[test]
    fn sfx_bypasses_voice_limiter_and_member_gain_and_only_follows_master_gain() {
        let mut m = mixer();
        m.add_source("voice".into());
        m.set_source_gain(&"voice".into(), 2.0);
        m.push(&"voice".into(), &[0.0]);
        m.play_sfx(&[0.95]);
        let mut out = vec![0.0];
        m.mix_into(&mut out);
        assert!((out[0] - 0.95).abs() < 1e-6, "音效应保持原始采样，不受成员增益影响");

        m.set_master_gain(0.5);
        m.play_sfx(&[0.95]);
        m.mix_into(&mut out);
        assert!((out[0] - 0.475).abs() < 1e-6, "音效只受整体音量影响");
    }

    #[test]
    fn two_sources_sum_together() {
        let mut m = mixer();
        assert!(m.add_source("a".into()));
        assert!(m.add_source("b".into()));
        m.push(&"a".into(), &[0.5, 0.5, 0.5]);
        m.push(&"b".into(), &[0.25, 0.25, 0.25]);
        let mut out = vec![0.0; 3];
        m.mix_into(&mut out);
        assert_eq!(out, vec![0.75, 0.75, 0.75], "两路必须同时相加");
    }

    #[test]
    fn single_source_overflow_only_affects_itself() {
        let mut m = mixer();
        m.add_source("a".into());
        // a 路灌入超过 9600：只保留最后 9600 个（值域 [-0.5, 0.5)，避免削波干扰断言）
        let samples: Vec<f32> = (0..MIX_BUFFER_SAMPLES + 100)
            .map(|i| (i as f32 / 1000.0).fract() - 0.5)
            .collect();
        m.push(&"a".into(), &samples);
        assert_eq!(m.buffered(&"a".into()), Some(MIX_BUFFER_SAMPLES), "超限后长度保持 9600");
        let mut out = vec![0.0; MIX_BUFFER_SAMPLES];
        m.mix_into(&mut out);
        assert_eq!(out[0], samples[100], "队首 100 个采样应被丢弃");
        assert_eq!(
            out[MIX_BUFFER_SAMPLES - 1],
            samples[MIX_BUFFER_SAMPLES + 99],
            "队尾保留最新数据"
        );
        // b 路独立添加，不受 a 路溢出影响
        m.add_source("b".into());
        m.push(&"b".into(), &[0.7; 10]);
        assert_eq!(m.buffered(&"b".into()), Some(10));
        // a 耗尽后 b 继续正常播放
        let mut out2 = vec![0.0; 10];
        m.mix_into(&mut out2);
        assert_eq!(out2, [0.7; 10]);
    }

    #[test]
    fn exhausted_source_contributes_silence_without_repeating() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.5; 3]);
        m.push(&"b".into(), &[0.1; 10]);
        let mut out = vec![0.0; 10];
        m.mix_into(&mut out);
        // 前 3 个：0.5+0.1=0.6；a 耗尽后只剩 b 的 0.1，不重复 a 的旧采样
        assert_eq!(out[0], 0.6);
        assert_eq!(out[2], 0.6);
        assert_eq!(out[3], 0.1);
        assert_eq!(out[9], 0.1);
    }

    #[test]
    fn new_data_continues_after_exhaustion() {
        let mut m = mixer();
        m.add_source("a".into());
        m.push(&"a".into(), &[0.5; 2]);
        let mut out = vec![0.0; 2];
        m.mix_into(&mut out);
        assert_eq!(out, vec![0.5, 0.5]);
        // 耗尽后再来新数据：从新数据继续播放
        m.push(&"a".into(), &[0.3; 2]);
        let mut out2 = vec![0.0; 2];
        m.mix_into(&mut out2);
        assert_eq!(out2, vec![0.3, 0.3], "不得重复旧数据，必须从新数据继续");
    }

    #[test]
    fn summing_is_soft_limited_without_wrapping() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.9]);
        m.push(&"b".into(), &[0.9]);
        let mut out = vec![0.0; 1];
        m.mix_into(&mut out);
        assert!(out[0] > 0.9 && out[0] < 1.0, "超出拐点应平滑限幅：{}", out[0]);
        let mut m2 = mixer();
        m2.add_source("a".into());
        m2.add_source("b".into());
        m2.push(&"a".into(), &[-0.9]);
        m2.push(&"b".into(), &[-0.9]);
        let mut out2 = vec![0.0; 1];
        m2.mix_into(&mut out2);
        assert!(
            out2[0] < -0.9 && out2[0] > -1.0,
            "反向超出也应平滑限幅且不回绕：{}",
            out2[0]
        );
    }

    #[test]
    fn removed_source_no_longer_mixes() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.5, 0.5]);
        m.push(&"b".into(), &[0.1, 0.1]);
        assert!(m.remove_source(&"a".into()));
        assert!(!m.remove_source(&"a".into()), "重复移除返回 false");
        let mut out = vec![0.0; 2];
        m.mix_into(&mut out);
        assert_eq!(out, vec![0.1, 0.1], "移除后其数据不再参与混合");
        assert_eq!(m.source_count(), 1);
    }

    #[test]
    fn duplicate_add_is_rejected() {
        let mut m = mixer();
        assert!(m.add_source("a".into()));
        assert!(!m.add_source("a".into()), "重复添加必须被拒绝（去重）");
    }

    #[test]
    fn clear_removes_all_sources() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.5; 5]);
        m.clear();
        assert_eq!(m.source_count(), 0);
        let mut out = vec![0.0; 5];
        m.mix_into(&mut out);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    fn tone(len: usize, freq: f32) -> Vec<f32> {
        (0..len)
            .map(|i| {
                0.5 * (i as f32 * 2.0 * std::f32::consts::PI * freq / 48_000.0).sin()
            })
            .collect()
    }

    #[test]
    fn renderer_resamples_48k_to_44k_with_continuous_phase() {
        let input = tone(48_000, 220.0);
        let mut m = Mixer::new(64_000);
        m.add_source("a".to_string());
        m.push(&"a".to_string(), &input);

        // 期望值：一次性重采样（分块输入与一次性输入逐采样一致由 resample 测试保证）
        let mut direct = Resampler::new(48_000, 44_100);
        let mut expected = Vec::new();
        direct.process_into(&input, &mut expected);
        assert!(
            (expected.len() as i64 - 44_100).abs() <= 16,
            "1s 48k 输入应产出约 44100 采样，实际 {}",
            expected.len()
        );

        let mut renderer = OutputRenderer::new(44_100);
        let mut out = vec![0.0f32; expected.len()];
        renderer.render_mono(&mut m, &mut out);
        assert_eq!(out, expected, "拉取式重采样必须与一次性重采样逐采样一致");

        // 相位连续 ⇒ 相邻输出差有界（220Hz@44.1k 幅值 0.5 每采样 < 0.05）
        for w in out.windows(2) {
            assert!(
                (w[1] - w[0]).abs() < 0.05,
                "相位断裂：{} → {}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn mono_is_duplicated_to_all_output_channels() {
        for channels in [2usize, 4] {
            let input: Vec<f32> = (0..480).map(|i| i as f32 / 480.0 * 0.5).collect();
            let mut m = Mixer::new(4_800);
            m.add_source("a".to_string());
            m.push(&"a".to_string(), &input);

            let mut renderer = OutputRenderer::new(48_000);
            let mut out = vec![-1.0f32; input.len() * channels];
            renderer.render_interleaved(&mut m, &mut out, channels);
            for (i, expected) in input.iter().enumerate() {
                for ch in 0..channels {
                    assert_eq!(
                        out[i * channels + ch],
                        *expected,
                        "{channels} 声道：声道 {ch} 的第 {i} 帧必须复制单声道采样"
                    );
                }
            }
        }
    }

    #[test]
    fn silence_fill_and_split_render_match_single_render() {
        let input = tone(480, 220.0);
        let make_mixer = || {
            let mut m = Mixer::<String>::new(MIX_BUFFER_SAMPLES);
            m.add_source("a".into());
            m.push(&"a".into(), &input);
            m
        };

        // 一次 render 1000 帧
        let mut single_mixer = make_mixer();
        let mut single_renderer = OutputRenderer::new(44_100);
        let mut single = vec![0.0f32; 1000];
        single_renderer.render_mono(&mut single_mixer, &mut single);

        // 分两次 render（模拟跨回调），拼接必须与一次 render 逐采样一致
        let mut split_mixer = make_mixer();
        let mut split_renderer = OutputRenderer::new(44_100);
        let mut first = vec![0.0f32; 441];
        let mut second = vec![0.0f32; 559];
        split_renderer.render_mono(&mut split_mixer, &mut first);
        split_renderer.render_mono(&mut split_mixer, &mut second);
        let joined: Vec<f32> = first.iter().chain(second.iter()).copied().collect();
        assert_eq!(
            joined, single,
            "分两次 render 的拼接必须与一次 render 一致（跨回调相位连续）"
        );

        // 源耗尽后输出静音（不重复旧数据）：480 采样 @48k 约产出 440 采样 @44.1k
        assert!(
            single[..400].iter().any(|s| s.abs() > 0.01),
            "前段应包含输入语音采样"
        );
        assert!(
            single[600..].iter().all(|s| *s == 0.0),
            "源耗尽后必须全零静音填充"
        );

        // 没有任何源时同样输出全零静音
        let mut empty = Mixer::<String>::new(MIX_BUFFER_SAMPLES);
        let mut empty_renderer = OutputRenderer::new(44_100);
        let mut silent = vec![1.0f32; 64];
        empty_renderer.render_mono(&mut empty, &mut silent);
        assert!(silent.iter().all(|s| *s == 0.0), "空混音器必须输出静音");
    }

    #[test]
    fn default_output_device_smoke() {
        if std::env::var_os("NBSPEAK_SKIP_HEAVY_TESTS").is_some() {
            println!("跳过真实输出设备冒烟测试（NBSPEAK_SKIP_HEAVY_TESTS）");
            return;
        }
        let mixer = Arc::new(Mutex::new(Mixer::<String>::new(MIX_BUFFER_SAMPLES)));
        {
            let mut guard = mixer.lock().unwrap();
            guard.add_source("smoke".into());
            // 写入静音采样，驱动真实设备的混合与重采样路径且不产生噪声
            guard.push(&"smoke".into(), &vec![0.0f32; FRAME_LEN_FOR_SMOKE]);
        }
        let mut player = match OutputPlayer::open_default(Arc::clone(&mixer)) {
            Ok(player) => player,
            Err(err) => {
                println!("跳过真实输出设备冒烟测试：{err}");
                return;
            }
        };
        println!(
            "默认输出设备：{} Hz / {} 声道",
            player.device_rate(),
            player.channels()
        );
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            player.try_recv_error().is_none(),
            "播放期间不应收到设备错误"
        );
        player.shutdown();
        assert_eq!(
            mixer.lock().unwrap().source_count(),
            0,
            "关闭时必须清空混音器"
        );

        // 停止后同一默认设备必须能被重新打开
        let mixer2 = Arc::new(Mutex::new(Mixer::<String>::new(MIX_BUFFER_SAMPLES)));
        let reopened = match OutputPlayer::open_default(Arc::clone(&mixer2)) {
            Ok(player) => player,
            Err(err) => panic!("停止后设备无法被重新打开：{err}"),
        };
        std::thread::sleep(Duration::from_millis(100));
        drop(reopened);
        assert_eq!(
            mixer2.lock().unwrap().source_count(),
            0,
            "Drop 也必须清空混音器"
        );
    }

    /// 冒烟测试写入的静音采样数（20ms @ 48 kHz）。
    const FRAME_LEN_FOR_SMOKE: usize = 960;

    #[test]
    fn per_source_gain_scales_only_that_source() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.5, 0.5]);
        m.push(&"b".into(), &[0.5, 0.5]);
        assert!(m.set_source_gain(&"a".into(), 0.5));
        assert!(!m.set_source_gain(&"missing".into(), 0.5));
        let mut out = vec![0.0; 2];
        m.mix_into(&mut out);
        assert!((out[0] - 0.75).abs() < 1e-6, "0.5*0.5 + 0.5 = 0.75，实际 {}", out[0]);
        // 0% 静音该源
        m.set_source_gain(&"a".into(), 0.0);
        m.push(&"a".into(), &[0.8]);
        m.push(&"b".into(), &[0.2]);
        let mut out = vec![0.0; 1];
        m.mix_into(&mut out);
        assert!((out[0] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn master_gain_scales_all_sources_and_zero_is_silent() {
        let mut m = mixer();
        m.add_source("a".into());
        m.add_source("b".into());
        m.push(&"a".into(), &[0.4]);
        m.push(&"b".into(), &[0.2]);
        m.set_master_gain(0.5);
        let mut out = vec![0.0; 1];
        m.mix_into(&mut out);
        assert!((out[0] - 0.3).abs() < 1e-6);
        // 0% 仍消费缓冲但输出静音
        m.set_master_gain(0.0);
        m.push(&"a".into(), &[0.4]);
        let mut out = vec![1.0; 1];
        m.mix_into(&mut out);
        assert_eq!(out[0], 0.0);
        assert_eq!(m.buffered(&"a".into()), Some(0), "0% 仍消费缓冲");
        // 恢复后可继续播放
        m.set_master_gain(1.0);
        m.push(&"a".into(), &[0.6]);
        m.push(&"b".into(), &[0.0]);
        let mut out = vec![0.0; 1];
        m.mix_into(&mut out);
        assert!((out[0] - 0.6).abs() < 1e-6);
    }

    #[test]
    fn share_source_gain_isolated_and_multiplied_by_master_gain() {
        let mut m = mixer();
        m.add_source("share:u2".into());
        m.add_source("TS1".into());
        m.push(&"share:u2".into(), &[0.5, 0.5]);
        m.push(&"TS1".into(), &[0.5, 0.5]);
        m.set_source_gain(&"share:u2".into(), 0.8);
        m.set_master_gain(0.5);
        let mut out = vec![0.0; 2];
        m.mix_into(&mut out);
        // (成员 0.5 + 共享 0.5*0.8) * 主音量 0.5 = 0.45
        assert!((out[0] - 0.45).abs() < 1e-6);
        // 共享 0% 仅静音共享源，仍消费其缓冲，成员语音不受影响
        m.set_source_gain(&"share:u2".into(), 0.0);
        m.push(&"share:u2".into(), &[0.5]);
        m.push(&"TS1".into(), &[0.5]);
        let mut out2 = vec![0.0; 1];
        m.mix_into(&mut out2);
        assert!((out2[0] - 0.25).abs() < 1e-6);
        assert_eq!(m.buffered(&"share:u2".into()), Some(0));
        // 共享 200% 走同一软限幅路径，不回绕
        m.set_master_gain(1.0);
        m.set_source_gain(&"share:u2".into(), 2.0);
        m.push(&"share:u2".into(), &[0.8, -0.8]);
        m.push(&"TS1".into(), &[0.0, 0.0]);
        let mut out3 = vec![0.0; 2];
        m.mix_into(&mut out3);
        assert!(out3[0] > 0.99 && out3[0] < 1.0);
        assert!(out3[1] < -0.99 && out3[1] > -1.0);
    }

    #[test]
    fn two_hundred_percent_gain_is_soft_limited_without_wrapping() {
        let mut m = mixer();
        m.add_source("a".into());
        m.push(&"a".into(), &[0.8, -0.8]);
        m.set_source_gain(&"a".into(), 2.0);
        let mut out = vec![0.0; 2];
        m.mix_into(&mut out);
        assert!(out[0] > 0.99 && out[0] < 1.0, "200% 正向应软限幅：{}", out[0]);
        assert!(out[1] < -0.99 && out[1] > -1.0, "200% 负向应软限幅且不回绕：{}", out[1]);
        assert_eq!(m.source_gain(&"a".into()), Some(2.0));
        // 超范围夹取
        m.set_source_gain(&"a".into(), 99.0);
        assert_eq!(m.source_gain(&"a".into()), Some(2.0));
        m.set_source_gain(&"a".into(), -5.0);
        assert_eq!(m.source_gain(&"a".into()), Some(0.0));
        m.set_master_gain(99.0);
        assert_eq!(m.master_gain(), 1.0);
    }
}
