//! Simple Voice Chat TCP plugin channels, UDP envelope framing, and AES-GCM cipher.

pub mod channels;
pub mod crypto;
pub mod udp;

use std::fmt;

use horizon_protocol::buf::{Reader, Writer};

pub use channels::{
    COMPATIBILITY_VERSION, ClientGroup, ClientboundVoicePacket, CreateGroupPacket, GroupType,
    JoinGroupPacket, LeaveGroupPacket, PlayerState, REGISTER_CHANNEL, RequestSecretPacket,
    SecretPacket, UpdateStatePacket, VoiceCodec, VolumeCategory, register_channels_payload,
};
pub use crypto::{CryptoError, VoiceSecret};
pub use udp::{
    AuthenticatePacket, GroupSoundPacket, LocationSoundPacket, MAGIC_BYTE, MAX_MIC_PACKET_BYTES,
    MAX_UDP_PACKET_SIZE, MicPacket, PingPacket, PlayerSoundPacket, UdpPacket, decode_server_packet,
    encode_client_packet,
};

/// Errors produced while encoding or decoding Simple Voice Chat wire messages.
#[derive(Debug)]
pub enum ProtocolError {
    Wire(horizon_protocol::Error),
    Crypto(CryptoError),
    TrailingBytes(usize),
    InvalidMagic(u8),
    InvalidPacketId(u8),
    InvalidCodec(u8),
    InvalidGroupType(i16),
    InvalidCount(i32),
    MissingPacketId,
    InvalidField(&'static str),
    PayloadTooLarge { size: usize, limit: usize },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(err) => write!(f, "wire decode error: {err}"),
            Self::Crypto(err) => write!(f, "voice crypto error: {err}"),
            Self::TrailingBytes(n) => write!(f, "unexpected {n} trailing bytes"),
            Self::InvalidMagic(m) => write!(f, "invalid voice UDP magic byte: 0x{m:02x}"),
            Self::InvalidPacketId(id) => write!(f, "unknown voice UDP packet id: 0x{id:02x}"),
            Self::InvalidCodec(c) => write!(f, "unknown voice codec byte: {c}"),
            Self::InvalidGroupType(t) => write!(f, "unknown voice group type: {t}"),
            Self::InvalidCount(n) => write!(f, "invalid item count: {n}"),
            Self::MissingPacketId => f.write_str("empty decrypted UDP voice payload"),
            Self::InvalidField(msg) => f.write_str(msg),
            Self::PayloadTooLarge { size, limit } => {
                write!(f, "voice payload {size} bytes exceeds limit {limit}")
            }
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Crypto(err) => Some(err),
            _ => None,
        }
    }
}

impl From<horizon_protocol::Error> for ProtocolError {
    fn from(err: horizon_protocol::Error) -> Self {
        Self::Wire(err)
    }
}

impl From<CryptoError> for ProtocolError {
    fn from(err: CryptoError) -> Self {
        Self::Crypto(err)
    }
}

fn ensure_eof(r: &Reader<'_>) -> Result<(), ProtocolError> {
    if r.remaining() == 0 {
        Ok(())
    } else {
        Err(ProtocolError::TrailingBytes(r.remaining()))
    }
}

fn read_opt_string(r: &mut Reader<'_>, max: usize) -> Result<Option<String>, ProtocolError> {
    if r.bool()? {
        Ok(Some(r.string(max)?))
    } else {
        Ok(None)
    }
}

fn write_opt_string(w: &mut Writer, value: Option<&str>) {
    match value {
        Some(s) => {
            w.bool(true);
            w.string(s);
        }
        None => w.bool(false),
    }
}

fn read_opt_uuid(r: &mut Reader<'_>) -> Result<Option<u128>, ProtocolError> {
    if r.bool()? {
        Ok(Some(r.uuid()?))
    } else {
        Ok(None)
    }
}

fn write_opt_uuid(w: &mut Writer, value: Option<u128>) {
    match value {
        Some(id) => {
            w.bool(true);
            w.uuid(id);
        }
        None => w.bool(false),
    }
}

fn validate_utf16_len(value: &str, max: usize, field: &'static str) -> Result<(), ProtocolError> {
    if value.encode_utf16().count() > max {
        return Err(ProtocolError::InvalidField(field));
    }
    Ok(())
}
