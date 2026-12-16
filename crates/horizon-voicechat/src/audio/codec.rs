//! Opus mono 48 kHz encoder and decoder wrappers (20 ms / 960-sample frames).

use crate::{FRAME_SAMPLES, SAMPLE_RATE};
use rusty_opus::{Application, Error, OpusDecoder, OpusEncoder, SignalType};

/// Default Opus bitrate for voice transmission (bits per second).
pub const DEFAULT_BITRATE_BPS: i32 = 32_000;
/// Maximum Opus frame packet size buffer used for voice frames.
pub const MAX_PACKET_BYTES: usize = 1500;

/// Stateful Opus voice encoder operating at 48 kHz mono.
pub struct VoiceEncoder {
    inner: OpusEncoder,
}

impl VoiceEncoder {
    /// Creates an encoder tuned for interactive speech at `bitrate_bps`.
    pub fn new(bitrate_bps: i32) -> Result<Self, Error> {
        Self::with_application(bitrate_bps, Application::Voip)
    }

    /// Creates a mono 48 kHz encoder using the requested Opus `application`.
    pub fn with_application(bitrate_bps: i32, application: Application) -> Result<Self, Error> {
        let mut inner = OpusEncoder::new(SAMPLE_RATE as i32, 1, application)?;
        inner.bitrate_bps = bitrate_bps;
        inner.use_inband_fec = true;
        inner.packet_loss_perc = 5;
        inner.signal_type = Some(SignalType::Voice);
        Ok(Self { inner })
    }

    /// Encodes one 960-sample 48 kHz mono frame into `output`, returning bytes written.
    pub fn encode(
        &mut self,
        pcm: &[f32; FRAME_SAMPLES],
        output: &mut [u8],
    ) -> Result<usize, Error> {
        self.inner.encode(pcm, FRAME_SAMPLES, output)
    }

    /// Encodes one 960-sample frame into a newly allocated packet vector.
    pub fn encode_vec(&mut self, pcm: &[f32; FRAME_SAMPLES]) -> Result<Vec<u8>, Error> {
        let mut buf = vec![0u8; MAX_PACKET_BYTES];
        let len = self.encode(pcm, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }
}

/// Stateful Opus voice decoder operating at 48 kHz mono.
pub struct VoiceDecoder {
    inner: OpusDecoder,
}

impl VoiceDecoder {
    /// Creates a mono 48 kHz decoder.
    pub fn new() -> Result<Self, Error> {
        let inner = OpusDecoder::new(SAMPLE_RATE as i32, 1)?;
        Ok(Self { inner })
    }

    /// Decodes a voice packet into `output`, returning decoded sample count.
    pub fn decode(
        &mut self,
        packet: &[u8],
        output: &mut [f32; FRAME_SAMPLES],
    ) -> Result<usize, Error> {
        self.inner.decode(packet, FRAME_SAMPLES, output)
    }

    /// Generates one 20 ms packet-loss concealment frame into `output`.
    pub fn decode_plc(&mut self, output: &mut [f32; FRAME_SAMPLES]) -> Result<usize, Error> {
        self.inner.decode(&[], FRAME_SAMPLES, output)
    }

    /// Resets decoder state cleanly between discontinuous talkspurts.
    pub fn reset(&mut self) -> Result<(), Error> {
        *self = Self::new()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_roundtrip_and_plc_produce_valid_frames() {
        let mut enc = VoiceEncoder::new(DEFAULT_BITRATE_BPS).unwrap();
        let mut dec = VoiceDecoder::new().unwrap();

        let pcm: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| {
            (2.0 * std::f32::consts::PI * 350.0 * i as f32 / SAMPLE_RATE as f32).sin() * 0.4
        });

        let packet = enc.encode_vec(&pcm).unwrap();
        assert!(!packet.is_empty());

        let mut decoded = [0.0f32; FRAME_SAMPLES];
        let count = dec.decode(&packet, &mut decoded).unwrap();
        assert_eq!(count, FRAME_SAMPLES);
        assert!(decoded.iter().all(|s| s.is_finite() && s.abs() <= 1.5));

        let mut plc = [0.0f32; FRAME_SAMPLES];
        let plc_count = dec.decode_plc(&mut plc).unwrap();
        assert_eq!(plc_count, FRAME_SAMPLES);
        assert!(plc.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn opus_rejects_malformed_packet_without_panicking() {
        let mut dec = VoiceDecoder::new().unwrap();
        let mut out = [0.0f32; FRAME_SAMPLES];
        assert!(dec.decode(&[0xFF, 0x03], &mut out).is_err());
    }
}
