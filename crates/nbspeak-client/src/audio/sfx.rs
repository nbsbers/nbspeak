//! 频道事件音效：内置 Qvantor（Freesound，CC0）WAV，运行时解码为 48 kHz 单声道采样。

use std::sync::OnceLock;
use std::time::Duration;

use super::resample::Resampler;

const JOIN_WAV: &[u8] = include_bytes!("../../resources/sfx/join.wav");
const LEAVE_WAV: &[u8] = include_bytes!("../../resources/sfx/leave.wav");
const MUTE_WAV: &[u8] = include_bytes!("../../resources/sfx/mute.wav");
const UNMUTE_WAV: &[u8] = include_bytes!("../../resources/sfx/unmute.wav");

const MIX_RATE: u32 = 48_000;

/// 内置音效回放增益（约 -6 dB），避免提示音盖过语音。
const SFX_GAIN: f32 = 0.5;

/// 频道事件音效。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundEffect {
    Join,
    Leave,
    Mute,
    Unmute,
}

impl SoundEffect {
    fn index(self) -> usize {
        match self {
            SoundEffect::Join => 0,
            SoundEffect::Leave => 1,
            SoundEffect::Mute => 2,
            SoundEffect::Unmute => 3,
        }
    }

    pub fn duration(self) -> Duration {
        Duration::from_secs_f64(samples(self).len() as f64 / MIX_RATE as f64)
    }
}

static SOUNDS: OnceLock<[Vec<f32>; 4]> = OnceLock::new();

/// 返回指定音效的 48 kHz 单声道采样（懒加载并缓存）。
pub fn samples(effect: SoundEffect) -> &'static [f32] {
    let all = SOUNDS.get_or_init(|| {
        [
            decode_wav(JOIN_WAV),
            decode_wav(LEAVE_WAV),
            decode_wav(MUTE_WAV),
            decode_wav(UNMUTE_WAV),
        ]
        .map(|mut sound| {
            for sample in &mut sound {
                *sample *= SFX_GAIN;
            }
            sound
        })
    });
    &all[effect.index()]
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?))
}

fn decode_wav(bytes: &[u8]) -> Vec<f32> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Vec::new();
    }
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits = 0u16;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = read_u32(bytes, pos + 4).unwrap_or(0) as usize;
        let body_start = pos + 8;
        let body_end = body_start.saturating_add(size).min(bytes.len());
        let body = &bytes[body_start..body_end];
        if id == b"fmt " && body.len() >= 16 {
            channels = read_u16(body, 2).unwrap_or(0).max(1);
            sample_rate = read_u32(body, 4).unwrap_or(0);
            bits = read_u16(body, 14).unwrap_or(0);
        } else if id == b"data" {
            data = Some(body);
        }
        pos = body_end + (size & 1);
    }
    if channels == 0 || sample_rate == 0 || bits != 16 {
        return Vec::new();
    }
    let Some(data) = data else {
        return Vec::new();
    };
    let channels_usize = channels as usize;
    let frame_bytes = channels_usize * 2;
    let frame_count = data.len() / frame_bytes;
    let mut mono = Vec::with_capacity(frame_count);
    for frame in 0..frame_count {
        let mut sum = 0.0f32;
        for ch in 0..channels_usize {
            let offset = frame * frame_bytes + ch * 2;
            let sample = i16::from_le_bytes([data[offset], data[offset + 1]]);
            sum += f32::from(sample) / 32_768.0;
        }
        mono.push(sum / channels_usize as f32);
    }
    if sample_rate == MIX_RATE {
        mono
    } else {
        let mut resampler = Resampler::new(sample_rate, MIX_RATE);
        let mut resampled = Vec::new();
        resampler.process_into(&mono, &mut resampled);
        resampled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_channel_effects_decode_to_48k_mono() {
        for effect in [
            SoundEffect::Join,
            SoundEffect::Leave,
            SoundEffect::Mute,
            SoundEffect::Unmute,
        ] {
            let data = samples(effect);
            assert!(data.len() > 4000, "{effect:?} 解码后应有一定时长");
            assert!(data.iter().all(|s| s.is_finite()));
            assert!(
                data.iter().any(|s| s.abs() > 0.01),
                "{effect:?} 不应为静音"
            );
        }
    }
}
