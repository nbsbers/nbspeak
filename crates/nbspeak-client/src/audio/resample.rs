//! 流式单声道重采样与 20ms 帧重排（960 采样 @ 48 kHz）。

use std::collections::VecDeque;

/// 48 kHz 单声道 20ms 帧的采样数。
pub const FRAME_SAMPLES: usize = 960;

/// 流式线性插值重采样器（分块输入与一次性输入逐采样一致）。
///
/// 相位由绝对计数现算：`r = next_out * step - base`；`last` 保存上块末尾采样。
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    /// 每个输出采样在输入域中的步长（in_rate / out_rate）。
    step: f64,
    /// 已产出/下一个待产出的输出序号（其绝对输入位置 = next_out * step）。
    next_out: u64,
    /// 当前输入块首采样的绝对索引。
    in_start: i64,
    /// 上一输入块的最后一个采样（首个调用前为 None）。
    last: Option<f32>,
}

impl Resampler {
    /// 创建重采样器；输入输出采样率相同则为直通模式。
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        Resampler {
            in_rate,
            out_rate,
            step: f64::from(in_rate) / f64::from(out_rate),
            next_out: 0,
            in_start: 0,
            last: None,
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// 处理一段输入，把输出采样追加到 `out`。
    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        if self.in_rate == self.out_rate {
            out.extend_from_slice(input);
            self.in_start += n as i64;
            self.last = Some(input[n - 1]);
            return;
        }

        // 虚拟序列 V：有 last 时 V[0]=last（绝对索引 in_start-1）、V[1..]=input；
        // 否则 V = input。输出 j 的绝对位置 p = j*step，相对位置 r = p - base。
        let has_last = self.last.is_some();
        let vlen = n + usize::from(has_last);
        let base = self.in_start - i64::from(has_last);
        let mut produced = 0u64;
        loop {
            let j = self.next_out + produced;
            let r = (j as f64 * self.step - base as f64).max(0.0);
            let i = r.floor() as usize;
            if i + 1 >= vlen {
                break; // 需要的下一个采样尚未到达
            }
            let frac = (r - i as f64) as f32;
            let a = self.virtual_sample(input, i);
            let b = self.virtual_sample(input, i + 1);
            out.push(a + (b - a) * frac);
            produced += 1;
        }
        self.next_out += produced;
        self.in_start += n as i64;
        self.last = Some(input[n - 1]);
    }

    /// 虚拟序列中的第 `i` 个采样。
    fn virtual_sample(&self, input: &[f32], i: usize) -> f32 {
        if self.last.is_some() {
            if i == 0 {
                self.last.unwrap()
            } else {
                input[i - 1]
            }
        } else {
            input[i]
        }
    }
}

/// 帧重排：定长帧（默认 960）。不足补零、余数保留到下一帧、
/// `drop_tail` 丢弃不足一帧的尾部。
pub struct FrameAssembler {
    buf: VecDeque<f32>,
    frame_len: usize,
}

impl FrameAssembler {
    pub fn new(frame_len: usize) -> FrameAssembler {
        FrameAssembler {
            buf: VecDeque::new(),
            frame_len,
        }
    }

    /// 追加源输出。
    pub fn push(&mut self, samples: &[f32]) {
        self.buf.extend(samples.iter().copied());
    }

    /// 取出下一帧：恰好 `frame_len` 个采样；缓冲不足时用零补齐。
    pub fn next_frame(&mut self) -> Vec<f32> {
        let mut frame = Vec::with_capacity(self.frame_len);
        for _ in 0..self.frame_len {
            frame.push(self.buf.pop_front().unwrap_or(0.0));
        }
        frame
    }

    /// 缓冲中未成帧的余数长度。
    pub fn remainder_len(&self) -> usize {
        self.buf.len()
    }

    /// 从队首丢弃最多 `max_len` 个采样（限制 FIFO 积压，见 80ms 上限）。
    pub fn trim_front(&mut self, max_len: usize) {
        if self.buf.len() > max_len {
            let drop = self.buf.len() - max_len;
            self.buf.drain(..drop);
        }
    }

    /// 停止：丢弃不足一帧的尾部（余数）。
    pub fn drop_tail(&mut self) {
        self.buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 期望输出长度（一次性输入）：输入域中最后一个可产出的输出位置 < n-1。
    #[test]
    fn resample_44100_to_48000_continuous_length() {
        let mut r = Resampler::new(44100, 48000);
        let input: Vec<f32> = (0..44100).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut out = Vec::new();
        r.process_into(&input, &mut out);
        assert!(
            (out.len() as i64 - 48000i64).abs() <= 16,
            "1s 输入应产出约 48000 采样，实际 {}",
            out.len()
        );
    }

    #[test]
    fn resample_48000_to_44100_continuous_length() {
        let mut r = Resampler::new(48000, 44100);
        let input: Vec<f32> = (0..48000).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut out = Vec::new();
        r.process_into(&input, &mut out);
        assert!(
            (out.len() as i64 - 44100i64).abs() <= 16,
            "1s 输入应产出约 44100 采样，实际 {}",
            out.len()
        );
    }

    #[test]
    fn same_rate_passthrough() {
        let mut r = Resampler::new(48000, 48000);
        let input: Vec<f32> = (0..1000).map(|i| i as f32 * 0.001).collect();
        let mut out = Vec::new();
        r.process_into(&input, &mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn chunked_input_matches_one_shot_exactly() {
        let input: Vec<f32> = (0..96_000).map(|i| ((i as f32) * 0.013).sin()).collect();

        let mut one_shot = Resampler::new(48000, 44100);
        let mut out_a = Vec::new();
        one_shot.process_into(&input, &mut out_a);

        for chunk_size in [1usize, 2, 7, 331, 960, 1440] {
            let mut chunked = Resampler::new(48000, 44100);
            let mut out_b = Vec::new();
            for chunk in input.chunks(chunk_size) {
                chunked.process_into(chunk, &mut out_b);
            }
            assert_eq!(
                out_a.len(),
                out_b.len(),
                "chunk={chunk_size}：输出长度必须一致"
            );
            assert_eq!(out_a, out_b, "chunk={chunk_size}：输出必须逐采样一致");
        }
    }

    #[test]
    fn upsampling_chunked_matches_one_shot_exactly() {
        let input: Vec<f32> = (0..44_100).map(|i| ((i as f32) * 0.007).sin()).collect();
        let mut one_shot = Resampler::new(44100, 48000);
        let mut out_a = Vec::new();
        one_shot.process_into(&input, &mut out_a);

        let mut chunked = Resampler::new(44100, 48000);
        let mut out_b = Vec::new();
        for chunk in input.chunks(317) {
            chunked.process_into(chunk, &mut out_b);
        }
        assert_eq!(out_a, out_b);
    }

    #[test]
    fn phase_is_continuous_across_calls() {
        // 用低频正弦跨块重采样：拼接结果与一次性结果一致即相位连续
        let input: Vec<f32> = (0..20_000)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 220.0 / 48000.0).sin())
            .collect();
        let mut r = Resampler::new(48000, 44100);
        let mut out = Vec::new();
        for chunk in input.chunks(960) {
            r.process_into(chunk, &mut out);
        }
        // 相位连续 ⇒ 不出现断裂：检查相邻输出差值有界（220Hz@44.1k 每采样 < 0.05）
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
    fn startup_frames_are_all_zero() {
        let mut asm = FrameAssembler::new(FRAME_SAMPLES);
        // 源连续 3 拍无输出
        let f1 = asm.next_frame();
        let f2 = asm.next_frame();
        let f3 = asm.next_frame();
        for frame in [f1, f2, f3] {
            assert_eq!(frame.len(), FRAME_SAMPLES);
            assert!(frame.iter().all(|s| *s == 0.0), "启动帧必须全零");
        }
    }

    #[test]
    fn oversized_output_splices_into_next_frame() {
        // 一次 1440 采样 → 第一帧 960，剩余 480 与后续 480 拼接成第二个完整帧
        let mut asm = FrameAssembler::new(FRAME_SAMPLES);
        let first: Vec<f32> = (0..1440).map(|i| i as f32).collect();
        let second: Vec<f32> = (1440..1920).map(|i| i as f32).collect();
        asm.push(&first);
        let f1 = asm.next_frame();
        assert_eq!(f1, (0..960).map(|i| i as f32).collect::<Vec<_>>());
        assert_eq!(asm.remainder_len(), 480);
        asm.push(&second);
        let f2 = asm.next_frame();
        let expected: Vec<f32> = (960..1920).map(|i| i as f32).collect();
        assert_eq!(f2, expected, "剩余 480 必须与新输出拼接");
    }

    #[test]
    fn arbitrary_chunking_matches_one_shot_assembly() {
        let input: Vec<f32> = (0..5000).map(|i| (i as f32 * 0.02).sin()).collect();
        // 一次性
        let mut a = FrameAssembler::new(FRAME_SAMPLES);
        a.push(&input);
        let mut frames_a = Vec::new();
        while a.remainder_len() >= FRAME_SAMPLES {
            frames_a.push(a.next_frame());
        }
        // 任意分块
        let mut b = FrameAssembler::new(FRAME_SAMPLES);
        let mut frames_b = Vec::new();
        for chunk in input.chunks(333) {
            b.push(chunk);
            while b.remainder_len() >= FRAME_SAMPLES {
                frames_b.push(b.next_frame());
            }
        }
        assert_eq!(frames_a, frames_b);
    }

    #[test]
    fn drop_tail_discards_remainder() {
        let mut asm = FrameAssembler::new(FRAME_SAMPLES);
        asm.push(&vec![1.0; 1440]);
        let _ = asm.next_frame();
        assert_eq!(asm.remainder_len(), 480);
        asm.drop_tail();
        assert_eq!(asm.remainder_len(), 0);
        // 丢弃后下一帧是全新补零帧，不包含旧余数
        let f = asm.next_frame();
        assert!(f.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn trim_front_limits_backlog() {
        let mut asm = FrameAssembler::new(FRAME_SAMPLES);
        asm.push(&vec![1.0; 5000]);
        asm.trim_front(960 * 4); // 80ms @ 48kHz
        assert_eq!(asm.remainder_len(), 960 * 4);
        let f = asm.next_frame();
        assert!(f.iter().all(|s| *s == 1.0), "丢弃最旧数据，保留新数据");
    }
}
