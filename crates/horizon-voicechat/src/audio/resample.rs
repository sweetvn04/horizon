//! Mono downmixing and 4-point Catmull-Rom resampling to 48 kHz.

/// Mixes interleaved multi-channel samples into mono by averaging each frame.
///
/// Does nothing when `channels == 0` or `interleaved` is empty.
pub fn downmix_to_mono(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels == 0 || interleaved.is_empty() {
        return;
    }
    if channels == 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    let inv = 1.0 / channels as f32;
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        out.push(sum * inv);
    }
}

/// Stateful mono resampler converting `src_rate` Hz streams to `dst_rate` Hz.
///
/// When `src_rate == dst_rate`, samples pass through with zero interpolation.
#[derive(Debug, Clone)]
pub struct MonoResampler {
    src_rate: u32,
    dst_rate: u32,
    step: f64,
    pos: f64,
    history: Vec<f32>,
}

impl MonoResampler {
    /// Creates a resampler from `src_rate` Hz to `dst_rate` Hz.
    ///
    /// # Errors
    ///
    /// Returns an error if either rate is `0`.
    pub fn new(src_rate: u32, dst_rate: u32) -> Result<Self, &'static str> {
        if src_rate == 0 || dst_rate == 0 {
            return Err("sample rates must be non-zero");
        }
        Ok(Self {
            src_rate,
            dst_rate,
            step: f64::from(src_rate) / f64::from(dst_rate),
            pos: 1.0,
            history: vec![0.0],
        })
    }

    /// Appends mono `input` samples at `src_rate` and pushes resampled `dst_rate`
    /// samples into `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.src_rate == self.dst_rate {
            out.extend_from_slice(input);
            return;
        }
        self.history.extend_from_slice(input);
        while (self.pos.floor() as usize) + 2 < self.history.len() {
            let idx = self.pos.floor() as usize;
            let frac = (self.pos - idx as f64) as f32;
            let sample = catmull_rom(
                self.history[idx - 1],
                self.history[idx],
                self.history[idx + 1],
                self.history[idx + 2],
                frac,
            );
            out.push(sample.clamp(-1.0, 1.0));
            self.pos += self.step;
        }
        let drop_count = (self.pos.floor() as usize).saturating_sub(1);
        if drop_count > 0 {
            self.history.drain(..drop_count);
            self.pos -= drop_count as f64;
        }
    }

    /// Clears buffered interpolation state.
    pub fn reset(&mut self) {
        self.history.clear();
        self.history.push(0.0);
        self.pos = 1.0;
    }
}

#[inline]
fn catmull_rom(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_handles_mono_stereo_and_zero_channels() {
        let mut out = Vec::new();
        downmix_to_mono(&[0.2, 0.4], 0, &mut out);
        assert!(out.is_empty());

        downmix_to_mono(&[0.2, 0.8, -0.5, 0.5], 2, &mut out);
        assert_eq!(out, vec![0.5, 0.0]);

        out.clear();
        downmix_to_mono(&[0.1, -0.2], 1, &mut out);
        assert_eq!(out, vec![0.1, -0.2]);
    }

    #[test]
    fn passthrough_at_matching_rate_is_exact() {
        let mut r = MonoResampler::new(48_000, 48_000).unwrap();
        let input = vec![0.25, -0.5, 0.75];
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn resamples_44100_to_48000_across_chunks_preserving_rate_and_sine_pitch() {
        let src_rate = 44_100u32;
        let dst_rate = 48_000u32;
        let freq = 440.0f32;
        let total_src = src_rate as usize;
        let input: Vec<f32> = (0..total_src)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / src_rate as f32).sin() * 0.5)
            .collect();

        let mut r = MonoResampler::new(src_rate, dst_rate).unwrap();
        let mut out = Vec::new();
        for chunk in input.chunks(441) {
            r.process(chunk, &mut out);
        }

        // Expect close to 48,000 samples (minus the 2-sample cubic lookahead tail).
        assert!(
            (47_990..=48_002).contains(&out.len()),
            "unexpected output len: {}",
            out.len()
        );

        // Count positive zero crossings over the steady middle half (0.5 s => ~220 cycles).
        let mid = &out[12_000..36_000];
        let crossings = mid.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!(
            (218..=222).contains(&crossings),
            "expected ~220 zero crossings at 440 Hz, got {crossings}"
        );
    }
}
