//! Minecraft TCP custom payload packets for Simple Voice Chat (`voicechat:*`).

use horizon_protocol::buf::{Reader, Writer};

use super::{
    ProtocolError,
    crypto::{SECRET_LEN, VoiceSecret},
    ensure_eof, read_opt_string, read_opt_uuid, validate_utf16_len, write_opt_string,
    write_opt_uuid,
};

/// Wire compatibility version matching Simple Voice Chat `2.6.28+26.3`.
pub const COMPATIBILITY_VERSION: i32 = 20;

/// Standard Minecraft plugin channel registration identifier.
pub const REGISTER_CHANNEL: &str = "minecraft:register";

// Client -> Server plugin channels.
pub const CHANNEL_REQUEST_SECRET: &str = "voicechat:request_secret";
pub const CHANNEL_UPDATE_STATE: &str = "voicechat:update_state";
pub const CHANNEL_SET_GROUP: &str = "voicechat:set_group";
pub const CHANNEL_CREATE_GROUP: &str = "voicechat:create_group";
pub const CHANNEL_LEAVE_GROUP: &str = "voicechat:leave_group";

// Server -> Client plugin channels.
pub const CHANNEL_SECRET: &str = "voicechat:secret";
pub const CHANNEL_PLAYER_STATE: &str = "voicechat:state";
pub const CHANNEL_PLAYER_STATES: &str = "voicechat:states";
pub const CHANNEL_REMOVE_STATE: &str = "voicechat:remove_state";
pub const CHANNEL_ADD_GROUP: &str = "voicechat:add_group";
pub const CHANNEL_REMOVE_GROUP: &str = "voicechat:remove_group";
pub const CHANNEL_JOINED_GROUP: &str = "voicechat:joined_group";
pub const CHANNEL_ADD_CATEGORY: &str = "voicechat:add_category";
pub const CHANNEL_REMOVE_CATEGORY: &str = "voicechat:remove_category";

/// All clientbound Simple Voice Chat channels announced over `minecraft:register`.
pub const S2C_CHANNELS: [&str; 9] = [
    CHANNEL_SECRET,
    CHANNEL_PLAYER_STATE,
    CHANNEL_PLAYER_STATES,
    CHANNEL_REMOVE_STATE,
    CHANNEL_ADD_GROUP,
    CHANNEL_REMOVE_GROUP,
    CHANNEL_JOINED_GROUP,
    CHANNEL_ADD_CATEGORY,
    CHANNEL_REMOVE_CATEGORY,
];

/// Max length constants mirrored from SVC packet classes.
const MAX_GENERIC_STRING: usize = 32_767;
const MAX_JOIN_PASSWORD: usize = 512;
const MAX_GROUP_NAME_SERVER: usize = 512;
const MAX_GROUP_NAME_CLIENT: usize = 24;
const MAX_CREATE_PASSWORD: usize = 24;
const MAX_CATEGORY_ID: usize = 16;
const MAX_CATEGORY_NAME: usize = 16;
const CATEGORY_ICON_PIXELS: usize = 16 * 16;
const MAX_PLAYER_STATES: usize = 65_535;
const MIN_PLAYER_STATE_BYTES: usize = 2 + 16 + 1 + 1;

/// Encodes the NUL-delimited channel list payload for `minecraft:register`.
pub fn register_channels_payload() -> Vec<u8> {
    S2C_CHANNELS.join("\0").into_bytes()
}

/// Returns `true` when `channel` belongs to Simple Voice Chat.
pub fn is_voicechat_channel(channel: &str) -> bool {
    channel.starts_with("voicechat:")
}

/// Opus application codec configured by the server (`ServerConfig.Codec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VoiceCodec {
    Voip = 0,
    Audio = 1,
    RestrictedLowDelay = 2,
}

impl VoiceCodec {
    pub fn from_wire(byte: u8) -> Result<Self, ProtocolError> {
        match byte {
            0 => Ok(Self::Voip),
            1 => Ok(Self::Audio),
            2 => Ok(Self::RestrictedLowDelay),
            other => Err(ProtocolError::InvalidCodec(other)),
        }
    }

    pub const fn to_wire(self) -> u8 {
        self as u8
    }
}

/// Group visibility/isolation mode (`Group.Type` / `GroupImpl.Type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i16)]
pub enum GroupType {
    Normal = 0,
    Open = 1,
    Isolated = 2,
}

impl GroupType {
    pub fn from_wire(value: i16) -> Result<Self, ProtocolError> {
        match value {
            0 => Ok(Self::Normal),
            1 => Ok(Self::Open),
            2 => Ok(Self::Isolated),
            other => Err(ProtocolError::InvalidGroupType(other)),
        }
    }

    pub const fn to_wire(self) -> i16 {
        self as i16
    }
}

/// Client -> Server `voicechat:request_secret`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestSecretPacket {
    pub compatibility_version: i32,
}

impl RequestSecretPacket {
    pub const fn current() -> Self {
        Self {
            compatibility_version: COMPATIBILITY_VERSION,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.i32(self.compatibility_version);
        w.data
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let compatibility_version = r.i32()?;
        ensure_eof(&r)?;
        Ok(Self {
            compatibility_version,
        })
    }
}

/// Client -> Server `voicechat:update_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateStatePacket {
    pub disabled: bool,
}

impl UpdateStatePacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bool(self.disabled);
        w.data
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let disabled = r.bool()?;
        ensure_eof(&r)?;
        Ok(Self { disabled })
    }
}

/// Client -> Server `voicechat:set_group`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinGroupPacket {
    pub group: u128,
    pub password: Option<String>,
}

impl JoinGroupPacket {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        if let Some(pw) = &self.password {
            validate_utf16_len(
                pw,
                MAX_JOIN_PASSWORD,
                "join group password exceeds 512 UTF-16 units",
            )?;
        }
        let mut w = Writer::new();
        w.uuid(self.group);
        write_opt_string(&mut w, self.password.as_deref());
        Ok(w.data)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let group = r.uuid()?;
        let password = read_opt_string(&mut r, MAX_JOIN_PASSWORD)?;
        ensure_eof(&r)?;
        Ok(Self { group, password })
    }
}

/// Client -> Server `voicechat:create_group`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateGroupPacket {
    pub name: String,
    pub password: Option<String>,
    pub group_type: GroupType,
}

impl CreateGroupPacket {
    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        validate_utf16_len(
            &self.name,
            MAX_GROUP_NAME_CLIENT,
            "group name exceeds 24 UTF-16 units",
        )?;
        if let Some(pw) = &self.password {
            validate_utf16_len(
                pw,
                MAX_CREATE_PASSWORD,
                "group password exceeds 24 UTF-16 units",
            )?;
        }
        let mut w = Writer::new();
        w.string(&self.name);
        write_opt_string(&mut w, self.password.as_deref());
        w.i16(self.group_type.to_wire());
        Ok(w.data)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let name = r.string(MAX_GROUP_NAME_CLIENT)?;
        let password = read_opt_string(&mut r, MAX_CREATE_PASSWORD)?;
        let group_type = GroupType::from_wire(r.i16()?)?;
        ensure_eof(&r)?;
        Ok(Self {
            name,
            password,
            group_type,
        })
    }
}

/// Client -> Server `voicechat:leave_group` (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaveGroupPacket;

impl LeaveGroupPacket {
    pub fn encode(&self) -> Vec<u8> {
        Vec::new()
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        if !data.is_empty() {
            return Err(ProtocolError::TrailingBytes(data.len()));
        }
        Ok(Self)
    }
}

/// Server -> Client `voicechat:secret`.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretPacket {
    pub secret: VoiceSecret,
    pub server_port: i32,
    pub player_uuid: u128,
    pub codec: VoiceCodec,
    pub mtu_size: i32,
    pub voice_chat_distance: f64,
    pub keep_alive: i32,
    pub groups_enabled: bool,
    pub voice_host: String,
    pub allow_recording: bool,
}

impl SecretPacket {
    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let raw_secret: [u8; SECRET_LEN] = r
            .bytes(SECRET_LEN)?
            .try_into()
            .map_err(|_| ProtocolError::InvalidField("invalid secret length"))?;
        let server_port = r.i32()?;
        let player_uuid = r.uuid()?;
        let codec = VoiceCodec::from_wire(r.u8()?)?;
        let mtu_size = r.i32()?;
        let voice_chat_distance = r.f64()?;
        let keep_alive = r.i32()?;
        let groups_enabled = r.bool()?;
        let voice_host = r.string(MAX_GENERIC_STRING)?;
        let allow_recording = r.bool()?;
        ensure_eof(&r)?;
        Ok(Self {
            secret: VoiceSecret::new(raw_secret),
            server_port,
            player_uuid,
            codec,
            mtu_size,
            voice_chat_distance,
            keep_alive,
            groups_enabled,
            voice_host,
            allow_recording,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        validate_utf16_len(
            &self.voice_host,
            MAX_GENERIC_STRING,
            "voice_host exceeds max length",
        )?;
        let mut w = Writer::new();
        w.bytes(self.secret.as_bytes());
        w.i32(self.server_port);
        w.uuid(self.player_uuid);
        w.u8(self.codec.to_wire());
        w.i32(self.mtu_size);
        w.f64(self.voice_chat_distance);
        w.i32(self.keep_alive);
        w.bool(self.groups_enabled);
        w.string(&self.voice_host);
        w.bool(self.allow_recording);
        Ok(w.data)
    }
}

/// Player voice state mirrored from `voicechat:state` and `voicechat:states`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerState {
    pub disabled: bool,
    pub disconnected: bool,
    pub uuid: u128,
    pub name: String,
    pub group: Option<u128>,
}

impl PlayerState {
    pub fn read_from(r: &mut Reader<'_>) -> Result<Self, ProtocolError> {
        let disabled = r.bool()?;
        let disconnected = r.bool()?;
        let uuid = r.uuid()?;
        let name = r.string(MAX_GENERIC_STRING)?;
        let group = read_opt_uuid(r)?;
        Ok(Self {
            disabled,
            disconnected,
            uuid,
            name,
            group,
        })
    }

    pub fn write_to(&self, w: &mut Writer) -> Result<(), ProtocolError> {
        validate_utf16_len(
            &self.name,
            MAX_GENERIC_STRING,
            "player state name exceeds max length",
        )?;
        w.bool(self.disabled);
        w.bool(self.disconnected);
        w.uuid(self.uuid);
        w.string(&self.name);
        write_opt_uuid(w, self.group);
        Ok(())
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let state = Self::read_from(&mut r)?;
        ensure_eof(&r)?;
        Ok(state)
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut w = Writer::new();
        self.write_to(&mut w)?;
        Ok(w.data)
    }
}

/// Group metadata received via `voicechat:add_group`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientGroup {
    pub id: u128,
    pub name: String,
    pub has_password: bool,
    pub persistent: bool,
    pub hidden: bool,
    pub group_type: GroupType,
}

impl ClientGroup {
    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let id = r.uuid()?;
        let name = r.string(MAX_GROUP_NAME_SERVER)?;
        let has_password = r.bool()?;
        let persistent = r.bool()?;
        let hidden = r.bool()?;
        let group_type = GroupType::from_wire(r.i16()?)?;
        ensure_eof(&r)?;
        Ok(Self {
            id,
            name,
            has_password,
            persistent,
            hidden,
            group_type,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        validate_utf16_len(
            &self.name,
            MAX_GROUP_NAME_SERVER,
            "client group name exceeds 512 UTF-16 units",
        )?;
        let mut w = Writer::new();
        w.uuid(self.id);
        w.string(&self.name);
        w.bool(self.has_password);
        w.bool(self.persistent);
        w.bool(self.hidden);
        w.i16(self.group_type.to_wire());
        Ok(w.data)
    }
}

/// Plugin volume category (`voicechat:add_category`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeCategory {
    pub id: String,
    pub name: String,
    pub name_translation_key: Option<String>,
    pub description: Option<String>,
    pub description_translation_key: Option<String>,
    pub icon: Option<Vec<i32>>,
}

impl VolumeCategory {
    pub fn decode(data: &[u8]) -> Result<Self, ProtocolError> {
        let mut r = Reader::new(data);
        let id = r.string(MAX_CATEGORY_ID)?;
        let name = r.string(MAX_CATEGORY_NAME)?;
        let name_translation_key = read_opt_string(&mut r, MAX_GENERIC_STRING)?;
        let description = read_opt_string(&mut r, MAX_GENERIC_STRING)?;
        let description_translation_key = read_opt_string(&mut r, MAX_GENERIC_STRING)?;
        let icon = if r.bool()? {
            if r.remaining() < CATEGORY_ICON_PIXELS * 4 {
                return Err(ProtocolError::InvalidField(
                    "truncated volume category icon",
                ));
            }
            let mut pixels = Vec::with_capacity(CATEGORY_ICON_PIXELS);
            for _ in 0..CATEGORY_ICON_PIXELS {
                pixels.push(r.i32()?);
            }
            Some(pixels)
        } else {
            None
        };
        ensure_eof(&r)?;
        Ok(Self {
            id,
            name,
            name_translation_key,
            description,
            description_translation_key,
            icon,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
        validate_utf16_len(
            &self.id,
            MAX_CATEGORY_ID,
            "category id exceeds 16 UTF-16 units",
        )?;
        validate_utf16_len(
            &self.name,
            MAX_CATEGORY_NAME,
            "category name exceeds 16 UTF-16 units",
        )?;
        let mut w = Writer::new();
        w.string(&self.id);
        w.string(&self.name);
        write_opt_string(&mut w, self.name_translation_key.as_deref());
        write_opt_string(&mut w, self.description.as_deref());
        write_opt_string(&mut w, self.description_translation_key.as_deref());
        match &self.icon {
            Some(pixels) => {
                if pixels.len() != CATEGORY_ICON_PIXELS {
                    return Err(ProtocolError::InvalidField(
                        "category icon must be 16x16 pixels",
                    ));
                }
                w.bool(true);
                for &px in pixels {
                    w.i32(px);
                }
            }
            None => w.bool(false),
        }
        Ok(w.data)
    }
}

/// Decoded Server -> Client `voicechat:*` plugin packet.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientboundVoicePacket {
    Secret(SecretPacket),
    PlayerState(PlayerState),
    PlayerStates(Vec<PlayerState>),
    RemovePlayerState(u128),
    AddGroup(ClientGroup),
    RemoveGroup(u128),
    JoinedGroup {
        group: Option<u128>,
        wrong_password: bool,
    },
    AddCategory(VolumeCategory),
    RemoveCategory(String),
}

impl ClientboundVoicePacket {
    /// Decodes a Server -> Client plugin payload if `channel` is a known SVC S2C channel.
    pub fn decode(channel: &str, data: &[u8]) -> Result<Option<Self>, ProtocolError> {
        match channel {
            CHANNEL_SECRET => SecretPacket::decode(data).map(Self::Secret).map(Some),
            CHANNEL_PLAYER_STATE => PlayerState::decode(data).map(Self::PlayerState).map(Some),
            CHANNEL_PLAYER_STATES => decode_player_states(data).map(Self::PlayerStates).map(Some),
            CHANNEL_REMOVE_STATE => decode_uuid_only(data)
                .map(Self::RemovePlayerState)
                .map(Some),
            CHANNEL_ADD_GROUP => ClientGroup::decode(data).map(Self::AddGroup).map(Some),
            CHANNEL_REMOVE_GROUP => decode_uuid_only(data).map(Self::RemoveGroup).map(Some),
            CHANNEL_JOINED_GROUP => decode_joined_group(data).map(Some),
            CHANNEL_ADD_CATEGORY => VolumeCategory::decode(data)
                .map(Self::AddCategory)
                .map(Some),
            CHANNEL_REMOVE_CATEGORY => decode_remove_category(data)
                .map(Self::RemoveCategory)
                .map(Some),
            _ => Ok(None),
        }
    }
}

fn decode_uuid_only(data: &[u8]) -> Result<u128, ProtocolError> {
    let mut r = Reader::new(data);
    let id = r.uuid()?;
    ensure_eof(&r)?;
    Ok(id)
}

fn decode_player_states(data: &[u8]) -> Result<Vec<PlayerState>, ProtocolError> {
    let mut r = Reader::new(data);
    let raw_count = r.i32()?;
    let Ok(count) = usize::try_from(raw_count) else {
        return Err(ProtocolError::InvalidCount(raw_count));
    };
    if count > MAX_PLAYER_STATES || count.saturating_mul(MIN_PLAYER_STATE_BYTES) > r.remaining() {
        return Err(ProtocolError::InvalidCount(raw_count));
    }
    let mut states = Vec::with_capacity(count);
    for _ in 0..count {
        states.push(PlayerState::read_from(&mut r)?);
    }
    ensure_eof(&r)?;
    Ok(states)
}

pub fn encode_player_states(states: &[PlayerState]) -> Result<Vec<u8>, ProtocolError> {
    let count = i32::try_from(states.len())
        .map_err(|_| ProtocolError::InvalidField("too many player states"))?;
    let mut w = Writer::new();
    w.i32(count);
    for state in states {
        state.write_to(&mut w)?;
    }
    Ok(w.data)
}

fn decode_joined_group(data: &[u8]) -> Result<ClientboundVoicePacket, ProtocolError> {
    let mut r = Reader::new(data);
    let group = read_opt_uuid(&mut r)?;
    let wrong_password = r.bool()?;
    ensure_eof(&r)?;
    Ok(ClientboundVoicePacket::JoinedGroup {
        group,
        wrong_password,
    })
}

fn decode_remove_category(data: &[u8]) -> Result<String, ProtocolError> {
    let mut r = Reader::new(data);
    let id = r.string(MAX_CATEGORY_ID)?;
    ensure_eof(&r)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_payload_lists_all_s2c_channels_nul_separated() {
        let payload = register_channels_payload();
        let text = std::str::from_utf8(&payload).unwrap();
        let channels: Vec<&str> = text.split('\0').collect();
        assert_eq!(channels.len(), 9);
        assert!(channels.contains(&"voicechat:secret"));
        assert!(channels.contains(&"voicechat:state"));
        assert!(channels.contains(&"voicechat:states"));
        assert!(channels.contains(&"voicechat:remove_state"));
        assert!(channels.contains(&"voicechat:add_group"));
        assert!(channels.contains(&"voicechat:remove_group"));
        assert!(channels.contains(&"voicechat:joined_group"));
        assert!(channels.contains(&"voicechat:add_category"));
        assert!(channels.contains(&"voicechat:remove_category"));
        assert!(!payload.ends_with(&[0]));
    }

    #[test]
    fn request_secret_matches_exact_be_i32_bytes() {
        let pkt = RequestSecretPacket::current();
        assert_eq!(pkt.encode(), [0x00, 0x00, 0x00, 20]);
        assert_eq!(
            RequestSecretPacket::decode(&[0x00, 0x00, 0x00, 20]).unwrap(),
            pkt
        );
    }

    #[test]
    fn secret_packet_roundtrip_exact_field_order() {
        // Hand-build exact FriendlyByteBuf bytes matching Java SecretPacket.toBytes.
        let secret_bytes = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let uuid: u128 = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;
        let mut wire = Vec::new();
        wire.extend_from_slice(&secret_bytes);
        wire.extend_from_slice(&24454_i32.to_be_bytes());
        wire.extend_from_slice(&uuid.to_be_bytes());
        wire.push(1); // VoiceCodec::Audio
        wire.extend_from_slice(&1024_i32.to_be_bytes());
        wire.extend_from_slice(&48.0_f64.to_be_bytes());
        wire.extend_from_slice(&1000_i32.to_be_bytes());
        wire.push(1); // groups_enabled = true
        wire.push(11); // voice_host len VarInt
        wire.extend_from_slice(b"example.org");
        wire.push(0); // allow_recording = false

        let decoded = match ClientboundVoicePacket::decode(CHANNEL_SECRET, &wire).unwrap() {
            Some(ClientboundVoicePacket::Secret(s)) => s,
            other => panic!("unexpected packet: {other:?}"),
        };
        assert_eq!(decoded.secret.as_bytes(), &secret_bytes);
        assert_eq!(decoded.server_port, 24454);
        assert_eq!(decoded.player_uuid, uuid);
        assert_eq!(decoded.codec, VoiceCodec::Audio);
        assert_eq!(decoded.mtu_size, 1024);
        assert_eq!(decoded.voice_chat_distance, 48.0);
        assert_eq!(decoded.keep_alive, 1000);
        assert!(decoded.groups_enabled);
        assert_eq!(decoded.voice_host, "example.org");
        assert!(!decoded.allow_recording);
        assert_eq!(decoded.encode().unwrap(), wire);
    }

    #[test]
    fn player_states_and_remove_state_decode_cleanly() {
        let s1 = PlayerState {
            disabled: false,
            disconnected: false,
            uuid: 1,
            name: "Alice".into(),
            group: None,
        };
        let s2 = PlayerState {
            disabled: true,
            disconnected: false,
            uuid: 2,
            name: "Bob".into(),
            group: Some(0xDEAD_BEEF),
        };
        let wire = encode_player_states(&[s1.clone(), s2.clone()]).unwrap();
        assert_eq!(i32::from_be_bytes(wire[..4].try_into().unwrap()), 2);

        let decoded = ClientboundVoicePacket::decode(CHANNEL_PLAYER_STATES, &wire).unwrap();
        assert_eq!(
            decoded,
            Some(ClientboundVoicePacket::PlayerStates(vec![s1, s2]))
        );

        let uuid_wire = 0x1234_5678_90ab_cdef_1234_5678_90ab_cdef_u128.to_be_bytes();
        let rem = ClientboundVoicePacket::decode(CHANNEL_REMOVE_STATE, &uuid_wire).unwrap();
        assert_eq!(
            rem,
            Some(ClientboundVoicePacket::RemovePlayerState(
                0x1234_5678_90ab_cdef_1234_5678_90ab_cdef
            ))
        );
    }

    #[test]
    fn groups_and_categories_roundtrip_and_validate() {
        let create = CreateGroupPacket {
            name: "Team Alpha".into(),
            password: Some("1234".into()),
            group_type: GroupType::Isolated,
        };
        let bytes = create.encode().unwrap();
        assert_eq!(CreateGroupPacket::decode(&bytes).unwrap(), create);

        let join = JoinGroupPacket {
            group: 42,
            password: None,
        };
        assert_eq!(
            JoinGroupPacket::decode(&join.encode().unwrap()).unwrap(),
            join
        );
        assert!(LeaveGroupPacket::decode(&LeaveGroupPacket.encode()).is_ok());
        assert!(LeaveGroupPacket::decode(&[0x01]).is_err());

        let group = ClientGroup {
            id: 77,
            name: "Lobby".into(),
            has_password: true,
            persistent: true,
            hidden: false,
            group_type: GroupType::Open,
        };
        let gbytes = group.encode().unwrap();
        assert_eq!(
            ClientboundVoicePacket::decode(CHANNEL_ADD_GROUP, &gbytes).unwrap(),
            Some(ClientboundVoicePacket::AddGroup(group))
        );

        let cat = VolumeCategory {
            id: "music".into(),
            name: "Music".into(),
            name_translation_key: Some("cat.music".into()),
            description: None,
            description_translation_key: None,
            icon: Some(vec![0xFF112233_u32 as i32; CATEGORY_ICON_PIXELS]),
        };
        let cbytes = cat.encode().unwrap();
        assert_eq!(
            ClientboundVoicePacket::decode(CHANNEL_ADD_CATEGORY, &cbytes).unwrap(),
            Some(ClientboundVoicePacket::AddCategory(cat))
        );
    }

    #[test]
    fn malformed_player_states_count_rejected_without_alloc_panic() {
        let bad_negative = (-5_i32).to_be_bytes();
        assert!(ClientboundVoicePacket::decode(CHANNEL_PLAYER_STATES, &bad_negative).is_err());

        let bad_huge = i32::MAX.to_be_bytes();
        assert!(ClientboundVoicePacket::decode(CHANNEL_PLAYER_STATES, &bad_huge).is_err());
    }
}
