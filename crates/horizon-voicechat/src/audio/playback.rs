//! Per-speaker incoming audio channel decoding, jitter buffering, and PCM conversion.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use horizon_hooks::voice::{VoiceAudioFrame, VoiceSpace};

use super::{
    codec::VoiceDecoder,
    jitter::{JitterBuffer, PopOutcome},
    talk::TalkCache,
};
use crate::{
    FRAME_SAMPLES, SAMPLE_RATE,
    protocol::udp::{GroupSoundPacket, LocationSoundPacket, PlayerSoundPacket},
};

const TARGET_JITTER_FRAMES: usize = 2;
const MAX_JITTER_WINDOW_FRAMES: u64 = 64;
const MAX_READY_FRAMES: usize = 256;
const STALE_TAIL_FLUSH_DELAY: Duration = Duration::from_millis(120);
const IDLE_CHANNEL_EXPIRY: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
struct BufferedOpus {
    data: Vec<u8>,
    space: VoiceSpace,
}

struct ChannelState {
    sender_uuid: u128,
    decoder: VoiceDecoder,
    jitter: JitterBuffer<BufferedOpus>,
    last_seq: Option<i64>,
    last_space: VoiceSpace,
    last_category: Option<String>,
    last_activity: Instant,
    flushed_tail: bool,
}

impl ChannelState {
    fn new(
        sender_uuid: u128,
        space: VoiceSpace,
        category: Option<String>,
        now: Instant,
    ) -> Result<Self, String> {
        let decoder = VoiceDecoder::new().map_err(|e| format!("opus decoder init failed: {e}"))?;
        Ok(Self {
            sender_uuid,
            decoder,
            jitter: JitterBuffer::new(TARGET_JITTER_FRAMES, MAX_JITTER_WINDOW_FRAMES),
            last_seq: None,
            last_space: space,
            last_category: category,
            last_activity: now,
            flushed_tail: true,
        })
    }
}

/// Decodes incoming SVC `SoundPacket`s across concurrent channels into ready mono frames.
pub struct VoicePlayback {
    channels: HashMap<u128, ChannelState>,
    ready: VecDeque<VoiceAudioFrame>,
}

impl Default for VoicePlayback {
    fn default() -> Self {
        Self::new()
    }
}

impl VoicePlayback {
    pub fn new() -> Self {
        Self {
            channels: HashMap::new(),
            ready: VecDeque::new(),
        }
    }

    pub fn push_player_sound(
        &mut self,
        pkt: PlayerSoundPacket,
        gain: f32,
        now: Instant,
        talk: &mut TalkCache,
    ) {
        self.push_sound(
            pkt.channel_id,
            pkt.sender,
            pkt.sequence_number,
            pkt.data,
            VoiceSpace::Player {
                distance: pkt.distance,
            },
            pkt.category,
            pkt.whispering,
            gain,
            now,
            talk,
        );
    }

    pub fn push_group_sound(
        &mut self,
        pkt: GroupSoundPacket,
        gain: f32,
        now: Instant,
        talk: &mut TalkCache,
    ) {
        self.push_sound(
            pkt.channel_id,
            pkt.sender,
            pkt.sequence_number,
            pkt.data,
            VoiceSpace::Centered,
            pkt.category,
            false,
            gain,
            now,
            talk,
        );
    }

    pub fn push_location_sound(
        &mut self,
        pkt: LocationSoundPacket,
        gain: f32,
        now: Instant,
        talk: &mut TalkCache,
    ) {
        self.push_sound(
            pkt.channel_id,
            pkt.sender,
            pkt.sequence_number,
            pkt.data,
            VoiceSpace::Location {
                position: pkt.location,
                distance: pkt.distance,
            },
            pkt.category,
            false,
            gain,
            now,
            talk,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_sound(
        &mut self,
        channel_id: u128,
        sender_uuid: u128,
        seq: i64,
        data: Vec<u8>,
        space: VoiceSpace,
        category: Option<String>,
        whispering: bool,
        gain: f32,
        now: Instant,
        talk: &mut TalkCache,
    ) {
        let ch = match self.channels.entry(channel_id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let Ok(ch) = ChannelState::new(sender_uuid, space, category.clone(), now) else {
                    return;
                };
                entry.insert(ch)
            }
        };
        ch.sender_uuid = sender_uuid;
        ch.last_space = space;
        ch.last_category = category.clone();

        // Negative sequence numbers come from server/plugin audio channels with raw LE 16-bit PCM.
        if seq < 0 {
            ch.last_activity = now;
            if data.is_empty() {
                talk.clear_speaking(sender_uuid);
            } else {
                let pcm = decode_le_i16_pcm(&data);
                if !pcm.is_empty() {
                    talk.record_speaking(sender_uuid, whispering, now);
                    push_bounded(
                        &mut self.ready,
                        VoiceAudioFrame {
                            channel_id,
                            sender_uuid,
                            samples: pcm,
                            rate: SAMPLE_RATE,
                            space,
                            gain,
                        },
                    );
                }
            }
            return;
        }

        // Empty payload explicitly signals end-of-speech (AudioChannel.java).
        if data.is_empty() {
            ch.last_activity = now;
            flush_channel(channel_id, ch, &mut self.ready, gain);
            talk.clear_speaking(sender_uuid);
            return;
        }

        // Handle sender restarting a fresh sequence counter after a pause.
        if let Some(prev) = ch.last_seq
            && seq <= prev
            && prev - seq > 32
            && now.duration_since(ch.last_activity) > Duration::from_millis(300)
        {
            ch.jitter.clear();
            let _ = ch.decoder.reset();
        }

        ch.last_seq = Some(seq);
        ch.last_activity = now;
        ch.flushed_tail = false;

        if let Ok(seq_u64) = u64::try_from(seq) {
            ch.jitter.push(seq_u64, BufferedOpus { data, space });
            if drain_jitter(channel_id, ch, false, &mut self.ready, gain) {
                talk.record_speaking(sender_uuid, whispering, now);
            }
        }
    }

    /// Removes the channel decoder for a disconnected player/source.
    pub fn remove_channel(&mut self, channel_id: u128) {
        self.channels.remove(&channel_id);
    }

    /// Flushes stalled trailing packets when a sender goes silent and drops idle decoders.
    pub fn maintain(&mut self, now: Instant, resolve_gain: &dyn Fn(u128, Option<&str>) -> f32) {
        let mut stale_ids = Vec::new();
        for (&channel_id, ch) in &mut self.channels {
            let idle = now.saturating_duration_since(ch.last_activity);
            if !ch.flushed_tail && idle >= STALE_TAIL_FLUSH_DELAY {
                let gain = resolve_gain(ch.sender_uuid, ch.last_category.as_deref());
                flush_channel(channel_id, ch, &mut self.ready, gain);
            }
            if idle >= IDLE_CHANNEL_EXPIRY {
                stale_ids.push(channel_id);
            }
        }
        for id in stale_ids {
            self.channels.remove(&id);
        }
    }

    /// Drains all decoded frames currently ready for the mixer.
    pub fn drain_ready(&mut self, out: &mut Vec<VoiceAudioFrame>) {
        out.extend(self.ready.drain(..));
    }

    /// Clears all channel decoders and buffered audio on disconnect.
    pub fn clear(&mut self) {
        self.channels.clear();
        self.ready.clear();
    }
}

fn flush_channel(
    channel_id: u128,
    ch: &mut ChannelState,
    ready: &mut VecDeque<VoiceAudioFrame>,
    gain: f32,
) {
    drain_jitter(channel_id, ch, true, ready, gain);
    ch.jitter.clear();
    let _ = ch.decoder.reset();
    ch.last_seq = None;
    ch.flushed_tail = true;
}

fn drain_jitter(
    channel_id: u128,
    ch: &mut ChannelState,
    flush: bool,
    ready: &mut VecDeque<VoiceAudioFrame>,
    gain: f32,
) -> bool {
    let mut emitted = false;
    loop {
        if !flush && !ch.jitter.ready_to_advance() {
            break;
        }
        let outcome = if flush {
            ch.jitter.flush_next()
        } else {
            ch.jitter.pop()
        };
        match outcome {
            PopOutcome::Ready(item) => {
                let mut pcm = [0.0f32; FRAME_SAMPLES];
                match ch.decoder.decode(&item.data, &mut pcm) {
                    Ok(count) if count > 0 => {
                        emitted = true;
                        push_bounded(
                            ready,
                            VoiceAudioFrame {
                                channel_id,
                                sender_uuid: ch.sender_uuid,
                                samples: pcm[..count].to_vec(),
                                rate: SAMPLE_RATE,
                                space: item.space,
                                gain,
                            },
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        log::debug!(
                            "Skipping malformed Opus frame on channel {channel_id:032x}: {err}"
                        );
                    }
                }
            }
            PopOutcome::Missing => {
                let mut pcm = [0.0f32; FRAME_SAMPLES];
                if let Ok(count) = ch.decoder.decode_plc(&mut pcm)
                    && count > 0
                {
                    emitted = true;
                    push_bounded(
                        ready,
                        VoiceAudioFrame {
                            channel_id,
                            sender_uuid: ch.sender_uuid,
                            samples: pcm[..count].to_vec(),
                            rate: SAMPLE_RATE,
                            space: ch.last_space,
                            gain,
                        },
                    );
                }
            }
            PopOutcome::Empty => break,
        }
    }
    emitted
}

fn decode_le_i16_pcm(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<2>();
    chunks
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0)
        .collect()
}

fn push_bounded(queue: &mut VecDeque<VoiceAudioFrame>, frame: VoiceAudioFrame) {
    while queue.len() >= MAX_READY_FRAMES {
        queue.pop_front();
    }
    queue.push_back(frame);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::codec::{DEFAULT_BITRATE_BPS, VoiceEncoder};

    #[test]
    fn opus_out_of_order_frames_decode_in_order_and_flush_cleanly() {
        let mut enc = VoiceEncoder::new(DEFAULT_BITRATE_BPS).unwrap();
        let make_pkt = |freq: f32, seq: i64, encoder: &mut VoiceEncoder| {
            let pcm: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| {
                (2.0 * std::f32::consts::PI * freq * i as f32 / SAMPLE_RATE as f32).sin() * 0.4
            });
            PlayerSoundPacket {
                channel_id: 1,
                sender: 2,
                data: encoder.encode_vec(&pcm).unwrap(),
                sequence_number: seq,
                distance: 48.0,
                whispering: false,
                category: None,
            }
        };

        let p0 = make_pkt(300.0, 0, &mut enc);
        let p1 = make_pkt(300.0, 1, &mut enc);
        let p2 = make_pkt(300.0, 2, &mut enc);
        let flush = PlayerSoundPacket {
            channel_id: 1,
            sender: 2,
            data: Vec::new(),
            sequence_number: 3,
            distance: 48.0,
            whispering: false,
            category: None,
        };

        let now = Instant::now();
        let mut pb = VoicePlayback::new();
        let mut talk = TalkCache::new();
        pb.push_player_sound(p2, 1.0, now, &mut talk);
        pb.push_player_sound(p0, 1.0, now, &mut talk);
        pb.push_player_sound(p1, 1.0, now, &mut talk);
        assert!(talk.is_talking(2, now));
        pb.push_player_sound(flush, 1.0, now, &mut talk);
        assert!(!talk.is_talking(2, now));

        let mut out = Vec::new();
        pb.drain_ready(&mut out);
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|f| f.samples.len() == FRAME_SAMPLES));
        assert!(
            matches!(out[0].space, VoiceSpace::Player { distance } if (distance - 48.0).abs() < 1e-6)
        );
    }

    #[test]
    fn negative_sequence_decodes_raw_little_endian_pcm_and_plc_handles_gaps() {
        let now = Instant::now();
        let mut pb = VoicePlayback::new();
        let mut talk = TalkCache::new();

        let mut raw_bytes = Vec::new();
        raw_bytes.extend_from_slice(&16_384_i16.to_le_bytes());
        raw_bytes.extend_from_slice(&(-16_384_i16).to_le_bytes());
        pb.push_location_sound(
            LocationSoundPacket {
                channel_id: 10,
                sender: 20,
                location: [1.0, 64.0, -2.0],
                data: raw_bytes,
                sequence_number: -1,
                distance: 24.0,
                category: None,
            },
            0.75,
            now,
            &mut talk,
        );

        let mut out = Vec::new();
        pb.drain_ready(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].samples.len(), 2);
        assert!((out[0].samples[0] - 0.5).abs() < 1e-4);
        assert!((out[0].samples[1] + 0.5).abs() < 1e-4);

        // Opus gap test: send seq 0, 1, 3 (missing 2) and flush.
        let mut enc = VoiceEncoder::new(DEFAULT_BITRATE_BPS).unwrap();
        let silence = [0.0f32; FRAME_SAMPLES];
        for seq in [0, 1, 3] {
            pb.push_group_sound(
                GroupSoundPacket {
                    channel_id: 99,
                    sender: 88,
                    data: enc.encode_vec(&silence).unwrap(),
                    sequence_number: seq,
                    category: None,
                },
                1.0,
                now,
                &mut talk,
            );
        }
        pb.push_group_sound(
            GroupSoundPacket {
                channel_id: 99,
                sender: 88,
                data: Vec::new(),
                sequence_number: 4,
                category: None,
            },
            1.0,
            now,
            &mut talk,
        );
        let mut plc_out = Vec::new();
        pb.drain_ready(&mut plc_out);
        assert_eq!(plc_out.len(), 4);
    }

    #[test]
    fn malformed_opus_frame_is_ignored_without_panicking() {
        let mut pb = VoicePlayback::new();
        let mut talk = TalkCache::new();
        let now = Instant::now();
        for seq in [0, 1] {
            pb.push_group_sound(
                GroupSoundPacket {
                    channel_id: 7,
                    sender: 8,
                    data: vec![0xFF, 0x00, 0xAB],
                    sequence_number: seq,
                    category: None,
                },
                1.0,
                now,
                &mut talk,
            );
        }
        pb.maintain(now + STALE_TAIL_FLUSH_DELAY, &|_, _| 1.0);
        let mut out = Vec::new();
        pb.drain_ready(&mut out);
        assert!(out.is_empty());
    }
}
