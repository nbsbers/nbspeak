//! 屏幕共享系统声音的 PCM 适配：交错 i16 帧 → 48 kHz 单声道 f32，供混音器播放。

use super::resample::Resampler;
use crate::session::playback_link::PlaybackLink;

/// 混音器内部采样率（48 kHz 单声道）。
pub const SHARE_MIX_RATE: u32 = 48_000;

/// 将任意声道数的交错 i16 帧下混为单声道 i16（各声道算术平均，避免溢出）。
/// 声道数为 0 返回空；声道数为 1 直接复制；末尾不足一帧的采样被忽略。
pub fn interleaved_stereo_to_mono_i16(samples: &[i16], channels: usize) -> Vec<i16> {
    if channels == 0 {
        return Vec::new();
    }
    if channels == 1 {
        return samples.to_vec();
    }
    let frames = samples.len() / channels;
    let mut out = Vec::with_capacity(frames);
    for frame in samples.chunks_exact(channels) {
        let sum: i64 = frame.iter().map(|s| i64::from(*s)).sum();
        let avg = sum / channels as i64;
        out.push(avg.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16);
    }
    out
}

/// 将交错 i16 帧下混为单声道 f32，归一化到 -1.0..=1.0。
pub fn pcm_i16_to_f32_mono(samples: &[i16], channels: usize) -> Vec<f32> {
    interleaved_stereo_to_mono_i16(samples, channels)
        .into_iter()
        .map(|s| s as f32 / 32_768.0)
        .collect()
}

/// 将立体声交错 i16 帧下混为单声道 f32（-1.0..=1.0）。
pub fn stereo_i16_to_f32_mono_interleaved(samples: &[i16]) -> Vec<f32> {
    pcm_i16_to_f32_mono(samples, 2)
}

/// 将单声道 i16 帧复制为交错立体声 i16（发送端 NativeAudioSource 使用）。
pub fn mono_i16_to_stereo_i16(samples: &[i16]) -> Vec<i16> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.push(s);
        out.push(s);
    }
    out
}

/// 单声道 f32 重采样：采样率相同直接复制；否则使用流式线性插值重采样器。
/// 任一采样率为 0 时返回空。
pub fn resample_mono_f32(samples: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    if in_rate == 0 || out_rate == 0 {
        return Vec::new();
    }
    if in_rate == out_rate {
        return samples.to_vec();
    }
    let mut resampler = Resampler::new(in_rate, out_rate);
    let mut out = Vec::new();
    resampler.process_into(samples, &mut out);
    out
}

/// 交错 i16 帧 → 48 kHz 单声道 f32（下混 + 重采样）。
pub fn pcm_i16_to_f32_mono_48k(samples: &[i16], channels: usize, sample_rate: u32) -> Vec<f32> {
    let mono = pcm_i16_to_f32_mono(samples, channels);
    resample_mono_f32(&mono, sample_rate, SHARE_MIX_RATE)
}

/// 将一路 P2P 共享系统声音 PCM 转成 48 kHz 单声道后写入 `PlaybackLink`
/// 的 `share:{publisher_id}` 独立混音源（不存在时自动创建）。
pub fn write_share_pcm(
    link: &mut PlaybackLink,
    publisher_id: &str,
    samples: &[i16],
    channels: usize,
    sample_rate: u32,
) {
    link.push_share_frames(publisher_id, samples, channels, sample_rate);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_downmix_averages_channels_without_overflow() {
        assert_eq!(interleaved_stereo_to_mono_i16(&[1000, 3000], 2), vec![2000]);
        assert_eq!(
            interleaved_stereo_to_mono_i16(&[-1000, -3000, 100, 300], 2),
            vec![-2000, 200]
        );
        assert_eq!(
            interleaved_stereo_to_mono_i16(&[i16::MAX, i16::MAX], 2),
            vec![i16::MAX]
        );
        assert_eq!(
            interleaved_stereo_to_mono_i16(&[i16::MIN, i16::MIN], 2),
            vec![i16::MIN]
        );
        // 3 声道与末尾不完整帧
        assert_eq!(interleaved_stereo_to_mono_i16(&[300, 600, 900, 123], 3), vec![600]);
        assert!(interleaved_stereo_to_mono_i16(&[1, 2], 0).is_empty());
    }

    #[test]
    fn mono_input_is_passthrough_and_normalized() {
        let samples = vec![-32768i16, -16384, 0, 16384, 32767];
        assert_eq!(interleaved_stereo_to_mono_i16(&samples, 1), samples);
        let f = pcm_i16_to_f32_mono(&samples, 1);
        assert_eq!(f[0], -1.0);
        assert_eq!(f[1], -0.5);
        assert_eq!(f[2], 0.0);
        assert_eq!(f[3], 0.5);
        assert!((f[4] - 32767.0 / 32768.0).abs() < 1e-6);
        // 立体声 f32 下混与 i16 下混一致
        let stereo = stereo_i16_to_f32_mono_interleaved(&[1000, 3000, -1000, -3000]);
        assert!((stereo[0] - 2000.0 / 32768.0).abs() < 1e-6);
        assert!((stereo[1] + 2000.0 / 32768.0).abs() < 1e-6);
    }

    #[test]
    fn mono_to_stereo_duplicates_samples() {
        assert_eq!(
            mono_i16_to_stereo_i16(&[1, -2, 3]),
            vec![1, 1, -2, -2, 3, 3]
        );
    }

    #[test]
    fn resample_same_rate_is_exact_copy() {
        let input: Vec<f32> = (0..100).map(|i| i as f32 * 0.01).collect();
        assert_eq!(resample_mono_f32(&input, 48_000, 48_000), input);
        assert!(resample_mono_f32(&input, 0, 48_000).is_empty());
    }

    #[test]
    fn resample_44100_to_48000_and_back() {
        let one_sec_44k: Vec<f32> = (0..44_100)
            .map(|i| (i as f32 * 0.01).sin() * 0.5)
            .collect();
        let up = resample_mono_f32(&one_sec_44k, 44_100, 48_000);
        assert!(
            (up.len() as i64 - 48_000).abs() <= 16,
            "44.1k→48k 1s 应≈48000，实际 {}",
            up.len()
        );
        let one_sec_48k: Vec<f32> = (0..48_000)
            .map(|i| (i as f32 * 0.01).sin() * 0.5)
            .collect();
        let down = resample_mono_f32(&one_sec_48k, 48_000, 44_100);
        assert!(
            (down.len() as i64 - 44_100).abs() <= 16,
            "48k→44.1k 1s 应≈44100，实际 {}",
            down.len()
        );
    }

    #[test]
    fn pcm_48k_stereo_to_mono_48k_preserves_length_and_level() {
        // 1000 帧立体声 48k，左右声道相反 → 下混为 0
        let stereo: Vec<i16> = (0..1000).flat_map(|i| [i as i16, (-i) as i16]).collect();
        let mono = pcm_i16_to_f32_mono_48k(&stereo, 2, 48_000);
        assert_eq!(mono.len(), 1000);
        assert!(mono.iter().all(|s| s.abs() < 1e-4));
    }
}
