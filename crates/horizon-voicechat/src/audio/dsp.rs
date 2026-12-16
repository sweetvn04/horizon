//! Voice DSP: microphone gain, RNNoise denoising, dBFS metering, and VAD/PTT gating.

use crate::{FRAME_SAMPLES, RNNOISE_FRAME_SAMPLES};
use nnnoiseless::DenoiseState;

/// Minimum reported level in dBFS for silence.
pub const MIN_DB: f32 = -127.0;
/// Maximum reported level in dBFS.
pub const MAX_DB: f32 = 0.0;
/// Default number of 20 ms frames to hold transmission after speech falls below threshold.
pub const DEFAULT_VAD_HOLD_FRAMES: u32 = 15;

/// Activation mode controlling when captured audio is transmitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceMode {
    PushToTalk,
    VoiceActivation,
}

/// Mutable user-facing DSP settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceConfig {
    /// Linear microphone multiplier (1.0 = 0 dB).
    pub mic_gain: f32,
    /// Enables RNNoise background noise suppression.
    pub denoise_enabled: bool,
    /// Activation threshold in dBFS (typically -60.0 .. -10.0).
    pub vad_threshold_db: f32,
    /// Hangover frames (20 ms each) kept active after level drops below threshold.
    pub vad_hold_frames: u32,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            mic_gain: 1.0,
            denoise_enabled: true,
            vad_threshold_db: -45.0,
            vad_hold_frames: DEFAULT_VAD_HOLD_FRAMES,
        }
    }
}

/// Output of processing one 20 ms (960-sample) mono 48 kHz frame.
#[derive(Debug, Clone)]
pub struct ProcessedFrame {
    pub samples: [f32; FRAME_SAMPLES],
    pub level_db: f32,
    pub speech_detected: bool,
    pub should_transmit: bool,
}

/// Computes root-mean-square signal level in dBFS, clamped to `[MIN_DB, MAX_DB]`.
pub fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return MIN_DB;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = if s.is_finite() { f64::from(s) } else { 0.0 };
            v * v
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms <= 1e-9 {
        return MIN_DB;
    }
    (20.0 * rms.log10() as f32).clamp(MIN_DB, MAX_DB)
}

/// Applies gain, optional RNNoise suppression, level metering, and VAD/PTT gating.
pub struct VoiceProcessor {
    denoise: Box<DenoiseState<'static>>,
    config: VoiceConfig,
    hold_remaining: u32,
    warmup_first_block: bool,
}

impl VoiceProcessor {
    /// Creates a new processor with `config`.
    pub fn new(config: VoiceConfig) -> Self {
        Self {
            denoise: DenoiseState::new(),
            config,
            hold_remaining: 0,
            warmup_first_block: true,
        }
    }

    pub fn config(&self) -> VoiceConfig {
        self.config
    }

    pub fn set_config(&mut self, config: VoiceConfig) {
        self.config = config;
    }

    /// Processes one 960-sample 48 kHz mono frame.
    pub fn process(
        &mut self,
        input: &[f32; FRAME_SAMPLES],
        mode: VoiceMode,
        ptt_held: bool,
        muted: bool,
    ) -> ProcessedFrame {
        let mut samples = [0.0f32; FRAME_SAMPLES];
        let gain = if self.config.mic_gain.is_finite() {
            self.config.mic_gain.max(0.0)
        } else {
            1.0
        };

        for (dst, &src) in samples.iter_mut().zip(input.iter()) {
            let clean = if src.is_finite() { src } else { 0.0 };
            *dst = (clean * gain).clamp(-1.0, 1.0);
        }

        if self.config.denoise_enabled {
            self.apply_rnnoise(&mut samples);
        } else {
            self.warmup_first_block = true;
        }

        let level_db = rms_db(&samples);
        let above = level_db >= self.config.vad_threshold_db;
        let speech_detected = if above {
            self.hold_remaining = self.config.vad_hold_frames;
            true
        } else if self.hold_remaining > 0 {
            self.hold_remaining -= 1;
            true
        } else {
            false
        };

        let should_transmit = !muted
            && match mode {
                VoiceMode::PushToTalk => ptt_held,
                VoiceMode::VoiceActivation => speech_detected,
            };

        ProcessedFrame {
            samples,
            level_db,
            speech_detected,
            should_transmit,
        }
    }

    fn apply_rnnoise(&mut self, frame: &mut [f32; FRAME_SAMPLES]) {
        const SCALE: f32 = i16::MAX as f32;
        const INV_SCALE: f32 = 1.0 / SCALE;
        let mut in_block = [0.0f32; RNNOISE_FRAME_SAMPLES];
        let mut out_block = [0.0f32; RNNOISE_FRAME_SAMPLES];

        for chunk in frame.as_chunks_mut::<RNNOISE_FRAME_SAMPLES>().0 {
            for (dst, &src) in in_block.iter_mut().zip(chunk.iter()) {
                *dst = src * SCALE;
            }
            self.denoise.process_frame(&mut out_block, &in_block);
            if self.warmup_first_block {
                // Discard RNNoise's initial fade-in artifact per nnnoiseless docs.
                chunk.fill(0.0);
                self.warmup_first_block = false;
            } else {
                for (dst, &src) in chunk.iter_mut().zip(out_block.iter()) {
                    *dst = (src * INV_SCALE).clamp(-1.0, 1.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_db_handles_silence_and_full_scale_sine() {
        assert_eq!(rms_db(&[]), MIN_DB);
        assert_eq!(rms_db(&[0.0; FRAME_SAMPLES]), MIN_DB);

        let sine: Vec<f32> = (0..FRAME_SAMPLES)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let db = rms_db(&sine);
        assert!((-3.2..=-2.9).contains(&db), "expected ~ -3.01 dB, got {db}");
    }

    #[test]
    fn vad_holds_for_configured_hangover_frames_and_mute_blocks_tx() {
        let config = VoiceConfig {
            denoise_enabled: false,
            vad_threshold_db: -30.0,
            vad_hold_frames: 2,
            ..VoiceConfig::default()
        };
        let mut proc = VoiceProcessor::new(config);

        let silence = [0.0f32; FRAME_SAMPLES];
        let r0 = proc.process(&silence, VoiceMode::VoiceActivation, false, false);
        assert!(!r0.speech_detected);
        assert!(!r0.should_transmit);

        let loud = [0.25f32; FRAME_SAMPLES];
        let r1 = proc.process(&loud, VoiceMode::VoiceActivation, false, false);
        assert!(r1.speech_detected);
        assert!(r1.should_transmit);

        // Hangover frame 1 and 2 still stay active; frame 3 drops off.
        assert!(
            proc.process(&silence, VoiceMode::VoiceActivation, false, false)
                .should_transmit
        );
        assert!(
            proc.process(&silence, VoiceMode::VoiceActivation, false, false)
                .should_transmit
        );
        assert!(
            !proc
                .process(&silence, VoiceMode::VoiceActivation, false, false)
                .should_transmit
        );

        // Mute blocks transmission even when PTT is held.
        let r_muted = proc.process(&loud, VoiceMode::PushToTalk, true, true);
        assert!(!r_muted.should_transmit);
    }

    #[test]
    fn rnnoise_keeps_output_finite_and_bounded() {
        let mut proc = VoiceProcessor::new(VoiceConfig::default());
        let tone: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| {
            (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 48_000.0).sin() * 0.2
        });

        for _ in 0..3 {
            let out = proc.process(&tone, VoiceMode::PushToTalk, true, false);
            assert!(out.samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            assert!(out.level_db.is_finite());
        }
    }
}
