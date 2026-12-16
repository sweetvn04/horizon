//! UDP datagram framing (`0xFF` envelope + AES-GCM encrypted inner packets `0x01..=0x0A`).

use horizon_protocol::buf::{Reader, Writer};

use super::{ProtocolError, crypto::VoiceSecret, ensure_eof, validate_utf16_len};

/// Wire envelope magic byte used by Simple Voice Chat UDP packets.
pub const MAGIC_BYTE: u8 = 0xFF;
/// Maximum encrypted UDP datagram size accepted/produced by Simple Voice Chat.
pub const MAX_UDP_PACKET_SIZE: usize = 2048;
/// Maximum Opus payload length inside `MicPacket`.
pub const MAX_MIC_PACKET_BYTES: usize = 1024;
/// Maximum audio payload length inside server->client `SoundPacket`s (handles Opus or raw 16-bit PCM).
pub const MAX_SOUND_PACKET_BYTES: usize = 16_384;
/// Maximum volume category identifier length in UTF-16 code units.
pub const MAX_CATEGORY_LEN: usize = 16;

const FLAG_WHISPERING: u8 = 0b0000_0001;
const FLAG_HAS_CATEGORY: u8 = 0b0000_0010;

/// C -> S `0x01`: microphone Opus frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicPacket {
    pub data: Vec<u8>,
    pub sequence_number: i64,
    pub whispering: bool,
}

/// S -> C `0x02`: 3D proximity voice frame from a player.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSoundPacket {
    pub channel_id: u128,
    pub sender: u128,
    pub data: Vec<u8>,
    pub sequence_number: i64,
    pub distance: f32,
    pub whispering: bool,
    pub category: Option<String>,
}

/// S -> C `0x03`: non-positional group voice frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSoundPacket {
    pub channel_id: u128,
    pub sender: u128,
    pub data: Vec<u8>,
    pub sequence_number: i64,
    pub category: Option<String>,
}

/// S -> C `0x04`: fixed world-coordinate audio frame.
#[derive(Debug, Clone, PartialEq)]
pub struct LocationSoundPacket {
    pub channel_id: u128,
    pub sender: u128,
    pub location: [f64; 3],
    pub data: Vec<u8>,
    pub sequence_number: i64,
    pub distance: f32,
    pub category: Option<String>,
}

/// C -> S `0x05`: UDP authentication handshake packet.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthenticatePacket {
    pub player_uuid: u128,
    pub secret: [u8; 16],
}

impl std::fmt::Debug for AuthenticatePacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthenticatePacket")
            .field("player_uuid", &format_args!("{:032x}", self.player_uuid))
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// S -> C & C -> S `0x07`: latency ping echo packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingPacket {
    pub id: u128,
    pub timestamp: i64,
}

/// Inner decrypted UDP voice packet (`[packet_id: u8][body...]`).
#[derive(Debug, Clone, PartialEq)]
pub enum UdpPacket {
    Mic(MicPacket),
    PlayerSound(PlayerSoundPacket),
    GroupSound(GroupSoundPacket),
    LocationSound(LocationSoundPacket),
    Authenticate(AuthenticatePacket),
    AuthenticateAck,
    Ping(PingPacket),
    KeepAlive,
    ConnectionCheck,
    ConnectionCheckAck,
}

impl UdpPacket {
    /// Returns the numeric packet ID byte (`0x01..=0x0A`).
    pub const fn packet_id(&self) -> u8 {
        match self {
            Self::Mic(_) => 0x01,
            Self::PlayerSound(_) => 0x02,
            Self::GroupSound(_) => 0x03,
            Self::LocationSound(_) => 0x04,
            Self::Authenticate(_) => 0x05,
            Self::AuthenticateAck => 0x06,
            Self::Ping(_) => 0x07,
            Self::KeepAlive => 0x08,
            Self::ConnectionCheck => 0x09,
            Self::ConnectionCheckAck => 0x0A,
        }
    }

    /// Serializes inner plaintext `[packet_id][body...]`.
    pub fn encode_inner(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut w = Writer::new();
        w.u8(self.packet_id());
        match self {
            Self::Mic(p) => {
                if p.data.len() > MAX_MIC_PACKET_BYTES {
                    return Err(ProtocolError::PayloadTooLarge {
                        size: p.data.len(),
                        limit: MAX_MIC_PACKET_BYTES,
                    });
                }
                w.byte_array(&p.data);
                w.i64(p.sequence_number);
                w.bool(p.whispering);
            }
            Self::PlayerSound(p) => {
                if p.data.len() > MAX_SOUND_PACKET_BYTES {
                    return Err(ProtocolError::PayloadTooLarge {
                        size: p.data.len(),
                        limit: MAX_SOUND_PACKET_BYTES,
                    });
                }
                w.uuid(p.channel_id);
                w.uuid(p.sender);
                w.byte_array(&p.data);
                w.i64(p.sequence_number);
                w.f32(p.distance);
                write_sound_flags_and_category(&mut w, p.whispering, p.category.as_deref())?;
            }
            Self::GroupSound(p) => {
                if p.data.len() > MAX_SOUND_PACKET_BYTES {
                    return Err(ProtocolError::PayloadTooLarge {
                        size: p.data.len(),
                        limit: MAX_SOUND_PACKET_BYTES,
                    });
                }
                w.uuid(p.channel_id);
                w.uuid(p.sender);
                w.byte_array(&p.data);
                w.i64(p.sequence_number);
                write_sound_flags_and_category(&mut w, false, p.category.as_deref())?;
            }
            Self::LocationSound(p) => {
                if p.data.len() > MAX_SOUND_PACKET_BYTES {
                    return Err(ProtocolError::PayloadTooLarge {
                        size: p.data.len(),
                        limit: MAX_SOUND_PACKET_BYTES,
                    });
                }
                w.uuid(p.channel_id);
                w.uuid(p.sender);
                w.f64(p.location[0]);
                w.f64(p.location[1]);
                w.f64(p.location[2]);
                w.byte_array(&p.data);
                w.i64(p.sequence_number);
                w.f32(p.distance);
                write_sound_flags_and_category(&mut w, false, p.category.as_deref())?;
            }
            Self::Authenticate(p) => {
                w.uuid(p.player_uuid);
                w.bytes(&p.secret);
            }
            Self::Ping(p) => {
                w.uuid(p.id);
                w.i64(p.timestamp);
            }
            Self::AuthenticateAck
            | Self::KeepAlive
            | Self::ConnectionCheck
            | Self::ConnectionCheckAck => {}
        }
        Ok(w.data)
    }

    /// Parses inner decrypted `[packet_id][body...]`.
    pub fn decode_inner(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(bytes);
        if r.remaining() == 0 {
            return Err(ProtocolError::MissingPacketId);
        }
        let id = r.u8()?;
        let packet = match id {
            0x01 => Self::Mic(MicPacket {
                data: r.byte_array(MAX_MIC_PACKET_BYTES)?,
                sequence_number: r.i64()?,
                whispering: r.bool()?,
            }),
            0x02 => {
                let channel_id = r.uuid()?;
                let sender = r.uuid()?;
                let data = r.byte_array(MAX_SOUND_PACKET_BYTES)?;
                let sequence_number = r.i64()?;
                let distance = r.f32()?;
                let (whispering, category) = read_sound_flags_and_category(&mut r)?;
                Self::PlayerSound(PlayerSoundPacket {
                    channel_id,
                    sender,
                    data,
                    sequence_number,
                    distance,
                    whispering,
                    category,
                })
            }
            0x03 => {
                let channel_id = r.uuid()?;
                let sender = r.uuid()?;
                let data = r.byte_array(MAX_SOUND_PACKET_BYTES)?;
                let sequence_number = r.i64()?;
                let (_whisper_unused, category) = read_sound_flags_and_category(&mut r)?;
                Self::GroupSound(GroupSoundPacket {
                    channel_id,
                    sender,
                    data,
                    sequence_number,
                    category,
                })
            }
            0x04 => {
                let channel_id = r.uuid()?;
                let sender = r.uuid()?;
                let x = r.f64()?;
                let y = r.f64()?;
                let z = r.f64()?;
                let data = r.byte_array(MAX_SOUND_PACKET_BYTES)?;
                let sequence_number = r.i64()?;
                let distance = r.f32()?;
                let (_whisper_unused, category) = read_sound_flags_and_category(&mut r)?;
                Self::LocationSound(LocationSoundPacket {
                    channel_id,
                    sender,
                    location: [x, y, z],
                    data,
                    sequence_number,
                    distance,
                    category,
                })
            }
            0x05 => {
                let player_uuid = r.uuid()?;
                let secret: [u8; 16] = r
                    .bytes(16)?
                    .try_into()
                    .map_err(|_| ProtocolError::InvalidField("invalid secret length"))?;
                Self::Authenticate(AuthenticatePacket {
                    player_uuid,
                    secret,
                })
            }
            0x06 => Self::AuthenticateAck,
            0x07 => Self::Ping(PingPacket {
                id: r.uuid()?,
                timestamp: r.i64()?,
            }),
            0x08 => Self::KeepAlive,
            0x09 => Self::ConnectionCheck,
            0x0A => Self::ConnectionCheckAck,
            other => return Err(ProtocolError::InvalidPacketId(other)),
        };
        ensure_eof(&r)?;
        Ok(packet)
    }
}

fn read_sound_flags_and_category(
    r: &mut Reader<'_>,
) -> Result<(bool, Option<String>), ProtocolError> {
    let flags = r.u8()?;
    let whispering = (flags & FLAG_WHISPERING) != 0;
    let category = if (flags & FLAG_HAS_CATEGORY) != 0 {
        Some(r.string(MAX_CATEGORY_LEN)?)
    } else {
        None
    };
    Ok((whispering, category))
}

fn write_sound_flags_and_category(
    w: &mut Writer,
    whispering: bool,
    category: Option<&str>,
) -> Result<(), ProtocolError> {
    let mut flags = 0u8;
    if whispering {
        flags |= FLAG_WHISPERING;
    }
    if let Some(cat) = category {
        validate_utf16_len(
            cat,
            MAX_CATEGORY_LEN,
            "sound category exceeds 16 UTF-16 units",
        )?;
        flags |= FLAG_HAS_CATEGORY;
    }
    w.u8(flags);
    if let Some(cat) = category {
        w.string(cat);
    }
    Ok(())
}

/// Encrypts and wraps a client -> server UDP packet (`0xFF | uuid | VarIntLen + AES-GCM`).
pub fn encode_client_packet(
    player_uuid: u128,
    secret: &VoiceSecret,
    packet: &UdpPacket,
) -> Result<Vec<u8>, ProtocolError> {
    encode_envelope(Some(player_uuid), secret, packet)
}

/// Unwraps and decrypts a server -> client UDP packet (`0xFF | VarIntLen + AES-GCM`).
pub fn decode_server_packet(
    datagram: &[u8],
    secret: &VoiceSecret,
) -> Result<UdpPacket, ProtocolError> {
    decode_envelope(datagram, false, secret).map(|(_, pkt)| pkt)
}

fn encode_envelope(
    player_uuid: Option<u128>,
    secret: &VoiceSecret,
    packet: &UdpPacket,
) -> Result<Vec<u8>, ProtocolError> {
    let inner = packet.encode_inner()?;
    let encrypted = secret.encrypt(&inner)?;
    let mut w = Writer::new();
    w.u8(MAGIC_BYTE);
    if let Some(uuid) = player_uuid {
        w.uuid(uuid);
    }
    w.byte_array(&encrypted);
    if w.data.len() > MAX_UDP_PACKET_SIZE {
        return Err(ProtocolError::PayloadTooLarge {
            size: w.data.len(),
            limit: MAX_UDP_PACKET_SIZE,
        });
    }
    Ok(w.data)
}

fn decode_envelope(
    datagram: &[u8],
    expect_uuid: bool,
    secret: &VoiceSecret,
) -> Result<(Option<u128>, UdpPacket), ProtocolError> {
    if datagram.len() > MAX_UDP_PACKET_SIZE {
        return Err(ProtocolError::PayloadTooLarge {
            size: datagram.len(),
            limit: MAX_UDP_PACKET_SIZE,
        });
    }
    let mut r = Reader::new(datagram);
    let magic = r.u8()?;
    if magic != MAGIC_BYTE {
        return Err(ProtocolError::InvalidMagic(magic));
    }
    let uuid = if expect_uuid { Some(r.uuid()?) } else { None };
    let encrypted = r.byte_array(MAX_UDP_PACKET_SIZE)?;
    ensure_eof(&r)?;
    let plaintext = secret.decrypt(&encrypted)?;
    let packet = UdpPacket::decode_inner(&plaintext)?;
    Ok((uuid, packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_envelope_matches_wire_layout_and_authenticates() {
        let secret = VoiceSecret::generate();
        let uuid = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
        let pkt = UdpPacket::Authenticate(AuthenticatePacket {
            player_uuid: uuid,
            secret: *secret.as_bytes(),
        });

        let datagram = encode_client_packet(uuid, &secret, &pkt).unwrap();
        assert_eq!(datagram[0], MAGIC_BYTE);
        assert_eq!(&datagram[1..17], &uuid.to_be_bytes());

        let (parsed_uuid, decoded) = decode_envelope(&datagram, true, &secret).unwrap();
        assert_eq!(parsed_uuid, Some(uuid));
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn server_sound_and_control_packets_roundtrip() {
        let secret = VoiceSecret::generate();
        let samples = vec![
            UdpPacket::AuthenticateAck,
            UdpPacket::KeepAlive,
            UdpPacket::ConnectionCheck,
            UdpPacket::ConnectionCheckAck,
            UdpPacket::Ping(PingPacket {
                id: 99,
                timestamp: 1_700_000_000_000,
            }),
            UdpPacket::Mic(MicPacket {
                data: vec![1, 2, 3, 4],
                sequence_number: 42,
                whispering: true,
            }),
            UdpPacket::PlayerSound(PlayerSoundPacket {
                channel_id: 11,
                sender: 22,
                data: vec![9, 8, 7],
                sequence_number: -1,
                distance: 32.5,
                whispering: true,
                category: Some("npc".into()),
            }),
            UdpPacket::GroupSound(GroupSoundPacket {
                channel_id: 33,
                sender: 44,
                data: vec![5, 6],
                sequence_number: 7,
                category: None,
            }),
            UdpPacket::LocationSound(LocationSoundPacket {
                channel_id: 55,
                sender: 66,
                location: [100.5, 64.0, -25.25],
                data: vec![0xAA, 0xBB],
                sequence_number: 8,
                distance: 16.0,
                category: Some("music".into()),
            }),
        ];

        for pkt in samples {
            let datagram = encode_envelope(None, &secret, &pkt).unwrap();
            let decoded = decode_server_packet(&datagram, &secret).unwrap();
            assert_eq!(decoded, pkt);
        }
    }

    #[test]
    fn reject_bad_magic_trailing_bytes_and_oversized_mic() {
        let secret = VoiceSecret::generate();
        let mut datagram = encode_envelope(None, &secret, &UdpPacket::KeepAlive).unwrap();
        datagram[0] = 0xFE;
        assert!(matches!(
            decode_server_packet(&datagram, &secret),
            Err(ProtocolError::InvalidMagic(0xFE))
        ));

        let inner_trailing = vec![0x08, 0x00];
        assert!(matches!(
            UdpPacket::decode_inner(&inner_trailing),
            Err(ProtocolError::TrailingBytes(1))
        ));

        let big_mic = UdpPacket::Mic(MicPacket {
            data: vec![0u8; MAX_MIC_PACKET_BYTES + 1],
            sequence_number: 1,
            whispering: false,
        });
        assert!(matches!(
            big_mic.encode_inner(),
            Err(ProtocolError::PayloadTooLarge { .. })
        ));
    }
}
