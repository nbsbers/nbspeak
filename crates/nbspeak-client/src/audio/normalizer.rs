//! 手写音量归一化：只在高音量时向下压缩增益，不放大任何信号。

/// 归一化目标 RMS 上限：-12 dBFS。
pub const NORMALIZER_TARGET_DBFS: f32 = -12.0;
/// 峰值上限，避免大音量瞬态仍过高。
pub const NORMALIZER_PEAK_CEILING: f32 = 0.6;
/// 增益恢复速度（每 20ms 帧）；压低立即生效。
const RELEASE: f32 = 0.05;

/// 向下音量归一化器，由采集处理线程独占。
#[derive(Debug, Clone)]
pub struct VolumeNormalizer {
    gain: f32,
}

impl VolumeNormalizer {
    pub fn new() -> VolumeNormalizer {
        VolumeNormalizer { gain: 1.0 }
    }

    /// 处理一帧 48 kHz 单声道采样，仅降低过高音量。
    pub fn process_frame(&mut self, frame: &mut [f32]) {
        if frame.is_empty() {
            return;
        }
        let mut sum_sq = 0.0f64;
        let mut peak = 0.0f32;
        for &sample in frame.iter() {
            if !sample.is_finite() {
                continue;
            }
            sum_sq += (sample as f64) * (sample as f64);
            peak = peak.max(sample.abs());
        }
        let rms = (sum_sq / frame.len() as f64).sqrt() as f32;
        let target_linear = 10.0f32.powf(NORMALIZER_TARGET_DBFS / 20.0);
        let mut target_gain = 1.0f32;
        if rms > target_linear {
            target_gain = target_gain.min(target_linear / rms);
        }
        if peak > NORMALIZER_PEAK_CEILING {
            target_gain = target_gain.min(NORMALIZER_PEAK_CEILING / peak);
        }
        if target_gain < self.gain {
            // 大音量立即压低到目标增益，避免前几帧仍过大。
            self.gain = target_gain;
        } else {
            self.gain += (target_gain - self.gain) * RELEASE;
        }
        self.gain = self.gain.clamp(0.0, 1.0);
        if (self.gain - 1.0).abs() < 1e-6 {
            self.gain = 1.0;
        }
        if self.gain >= 0.9999 {
            return;
        }
        for sample in frame.iter_mut() {
            if sample.is_finite() {
                *sample *= self.gain;
            }
        }
    }
}

impl Default for VolumeNormalizer {
    fn default() -> Self {
        Self::new()
    }
}
