//! 播放混音总线软限幅器。

/// 软限幅器线性区上限。
pub const SOFT_LIMIT_KNEE: f32 = 0.8;
/// 软限幅器渐近上限（留出余量，避免饱和到满幅）。
pub const SOFT_LIMIT_CEILING: f32 = 0.999;

/// 对单个采样做软限幅：低于拐点时保持线性，超过后平滑压向 ±0.999。
pub fn soft_limit_sample(sample: f32) -> f32 {
    if sample.is_nan() {
        return 0.0;
    }
    let abs = sample.abs();
    if abs <= SOFT_LIMIT_KNEE {
        return sample;
    }
    let span = SOFT_LIMIT_CEILING - SOFT_LIMIT_KNEE;
    let limited = SOFT_LIMIT_KNEE + span * ((abs - SOFT_LIMIT_KNEE) / span).tanh();
    limited.copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_is_monotonic_and_never_reaches_or_exceeds_unity() {
        let mut previous = 0.0;
        for x in [0.0f32, 0.5, 0.8, 0.81, 0.9, 1.0, 2.0, 100.0, f32::INFINITY] {
            let y = soft_limit_sample(x);
            assert!(y >= previous, "限幅器应单调：{x} -> {y}");
            if x == 0.0 {
                assert_eq!(y, 0.0);
            } else {
                assert!(y > 0.0 && y < 1.0, "限幅输出应小于 1：{x} -> {y}");
            }
            previous = y;
        }
        assert_eq!(soft_limit_sample(f32::NAN), 0.0);
        assert_eq!(soft_limit_sample(-0.5), -0.5, "线性区保持不变");
        assert!(soft_limit_sample(-100.0) <= -previous);
    }
}
