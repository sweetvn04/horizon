//! Session lifecycle state, `voicechat:*` plugin packet dispatch, and host resolution.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use horizon_hooks::voice::{Backend, KeyOutcome, OutboundPayload, ServerJoin, VoiceAudioFrame};

use super::{
    tx_worker::MicControls,
    udp_worker::{ConnectionPhase, UdpWorker, UdpWorkerConfig},
};
use crate::{
    audio::talk::TalkCache,
    config::VoiceConfigHandle,
    protocol::{
        ClientGroup, ClientboundVoicePacket, CreateGroupPacket, GroupType, JoinGroupPacket,
        LeaveGroupPacket, PlayerState, ProtocolError, RequestSecretPacket, SecretPacket,
        UpdateStatePacket, VolumeCategory,
        channels::{
            CHANNEL_CREATE_GROUP, CHANNEL_LEAVE_GROUP, CHANNEL_REQUEST_SECRET, CHANNEL_SET_GROUP,
            CHANNEL_UPDATE_STATE, REGISTER_CHANNEL, register_channels_payload,
        },
    },
};

/// High-level status summary of the active voice session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceStatus {
    Disconnected,
    AwaitingSecret,
    Udp(ConnectionPhase),
    Error,
}

#[derive(Default)]
struct SessionState {
    join: Option<ServerJoin>,
    outbound: VecDeque<OutboundPayload>,
    secret: Option<SecretPacket>,
    udp: Option<UdpWorker>,
    worker_error: Option<String>,
    player_states: HashMap<u128, PlayerState>,
    groups: HashMap<u128, ClientGroup>,
    own_group: Option<u128>,
    last_group_error: Option<String>,
    categories: HashMap<String, VolumeCategory>,
}

/// Global voice chat hook backend registered into `horizon_hooks::voice`.
pub struct VoiceBackend {
    state: Mutex<SessionState>,
    config: Arc<VoiceConfigHandle>,
    talk_cache: Arc<Mutex<TalkCache>>,
    close_channels: Arc<Mutex<Vec<u128>>>,
    connected_sync_pending: Arc<AtomicBool>,
    audio_out: Arc<Mutex<VecDeque<VoiceAudioFrame>>>,
}

impl VoiceBackend {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(SessionState::default()),
            config: Arc::new(VoiceConfigHandle::new()),
            talk_cache: Arc::new(Mutex::new(TalkCache::new())),
            close_channels: Arc::new(Mutex::new(Vec::new())),
            connected_sync_pending: Arc::new(AtomicBool::new(false)),
            audio_out: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn config(&self) -> &Arc<VoiceConfigHandle> {
        &self.config
    }

    /// Exposes shared microphone controls (mute/VAD/PTT/whisper/disabled).
    pub fn controls(&self) -> &Arc<MicControls> {
        self.config.controls()
    }

    /// Snapshot of current voice session connection status.
    pub fn status(&self) -> VoiceStatus {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.worker_error.is_some() {
            return VoiceStatus::Error;
        }
        if let Some(worker) = &state.udp {
            return VoiceStatus::Udp(worker.phase());
        }
        if state.join.is_some() {
            return VoiceStatus::AwaitingSecret;
        }
        VoiceStatus::Disconnected
    }

    pub fn own_uuid(&self) -> Option<u128> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .secret
            .as_ref()
            .map(|s| s.player_uuid)
            .or_else(|| state.join.as_ref().map(|j| j.player_uuid))
    }

    pub fn groups_enabled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .secret
            .as_ref()
            .is_some_and(|s| s.groups_enabled)
    }

    pub fn groups(&self) -> Vec<ClientGroup> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<ClientGroup> = state.groups.values().cloned().collect();
        list.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        list
    }

    pub fn own_group(&self) -> Option<ClientGroup> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let gid = state.own_group?;
        state.groups.get(&gid).cloned()
    }

    pub fn player_states(&self) -> Vec<PlayerState> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<PlayerState> = state.player_states.values().cloned().collect();
        list.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.uuid.cmp(&b.uuid))
        });
        list
    }

    pub fn player_state(&self, uuid: u128) -> Option<PlayerState> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .player_states
            .get(&uuid)
            .cloned()
    }

    pub fn categories(&self) -> Vec<VolumeCategory> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<VolumeCategory> = state.categories.values().cloned().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    pub fn last_group_error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_group_error
            .clone()
    }

    pub fn clear_group_error(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_group_error = None;
    }

    pub fn is_talking(&self, uuid: u128) -> bool {
        if self.own_uuid() == Some(uuid) {
            return self.controls().transmitting.load(Ordering::Acquire);
        }
        self.talk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_talking(uuid, Instant::now())
    }

    pub fn is_whispering(&self, uuid: u128) -> bool {
        if self.own_uuid() == Some(uuid) {
            let controls = self.controls();
            return controls.transmitting.load(Ordering::Acquire)
                && controls.whispering.load(Ordering::Acquire);
        }
        self.talk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_whispering(uuid, Instant::now())
    }

    pub fn set_muted(&self, muted: bool) {
        self.config.update(|s| s.muted = muted);
    }

    pub fn toggle_muted(&self) -> bool {
        self.config.update(|s| {
            s.muted = !s.muted;
            s.muted
        })
    }

    pub fn set_disabled(&self, disabled: bool) {
        self.config.update(|s| s.disabled = disabled);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.join.is_some() {
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_UPDATE_STATE.into(),
                data: UpdateStatePacket { disabled }.encode(),
            });
        }
    }

    pub fn toggle_disabled(&self) -> bool {
        let next = self.config.update(|s| {
            s.disabled = !s.disabled;
            s.disabled
        });
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.join.is_some() {
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_UPDATE_STATE.into(),
                data: UpdateStatePacket { disabled: next }.encode(),
            });
        }
        next
    }

    pub fn set_whispering(&self, whispering: bool) {
        self.controls()
            .whispering
            .store(whispering, Ordering::Release);
    }

    pub fn set_ptt_held(&self, held: bool) {
        self.controls().ptt_held.store(held, Ordering::Release);
    }

    pub fn create_group(
        &self,
        name: &str,
        password: Option<&str>,
        group_type: GroupType,
    ) -> Result<(), ProtocolError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(ProtocolError::InvalidField("group name cannot be empty"));
        }
        let clean_pw = password
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let pkt = CreateGroupPacket {
            name: trimmed.to_owned(),
            password: clean_pw,
            group_type,
        };
        let data = pkt.encode()?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.last_group_error = None;
        if state.join.is_some() {
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_CREATE_GROUP.into(),
                data,
            });
        }
        Ok(())
    }

    pub fn join_group(&self, group_id: u128, password: Option<&str>) -> Result<(), ProtocolError> {
        let clean_pw = password
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let pkt = JoinGroupPacket {
            group: group_id,
            password: clean_pw,
        };
        let data = pkt.encode()?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.last_group_error = None;
        if state.join.is_some() {
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_SET_GROUP.into(),
                data,
            });
        }
        Ok(())
    }

    pub fn leave_group(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.last_group_error = None;
        if state.join.is_some() {
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_LEAVE_GROUP.into(),
                data: LeaveGroupPacket.encode(),
            });
        }
    }

    fn clear_session_and_take_worker(state: &mut SessionState) -> Option<UdpWorker> {
        state.join = None;
        state.outbound.clear();
        state.secret = None;
        state.worker_error = None;
        state.player_states.clear();
        state.groups.clear();
        state.own_group = None;
        state.last_group_error = None;
        state.categories.clear();
        let old = state.udp.take();
        if let Some(worker) = &old {
            worker.signal_stop();
        }
        old
    }

    fn apply_secret(&self, secret: SecretPacket) {
        let (old_worker, start_config) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(join) = state.join.as_ref() else {
                log::warn!("Received voicechat:secret with no active server session");
                return;
            };

            let fallback_host = join
                .peer_ip
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    horizon_protocol::servers::parse_address(&join.address).map(|(host, _)| host)
                });

            let Some(fallback_host) = fallback_host else {
                log::warn!(
                    "Cannot determine voice server host for address {:?}",
                    join.address
                );
                state.worker_error = Some("unknown voice server host".into());
                return;
            };

            let (host, port) =
                match parse_address(&secret.voice_host, &fallback_host, secret.server_port) {
                    Ok(addr) => addr,
                    Err(err) => {
                        log::warn!("Invalid Simple Voice Chat server endpoint: {err}");
                        state.worker_error = Some(err);
                        return;
                    }
                };

            log::info!(
                "Received SVC secret (target={host}:{port}, codec={:?}, distance={}, keep_alive={}ms, groups={})",
                secret.codec,
                secret.voice_chat_distance,
                secret.keep_alive,
                secret.groups_enabled
            );

            let old_worker = state.udp.take();
            if let Some(w) = &old_worker {
                w.signal_stop();
            }

            let config = UdpWorkerConfig {
                host,
                port,
                player_uuid: secret.player_uuid,
                secret: secret.secret.clone(),
                keep_alive_ms: secret.keep_alive,
                codec: secret.codec,
                mtu_size: secret.mtu_size,
                enable_mic: true,
                controls: Arc::clone(self.controls()),
                config: Arc::clone(&self.config),
                talk_cache: Arc::clone(&self.talk_cache),
                close_channels: Arc::clone(&self.close_channels),
                connected_sync_pending: Arc::clone(&self.connected_sync_pending),
                audio_out: Arc::clone(&self.audio_out),
            };
            state.worker_error = None;
            state.secret = Some(secret);
            (old_worker, config)
        };

        // Join any replaced worker outside the session mutex.
        drop(old_worker);

        match UdpWorker::start(start_config) {
            Ok(worker) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                // Only attach if the player did not already disconnect while starting.
                if state.join.is_some() {
                    state.udp = Some(worker);
                } else {
                    drop(state);
                    drop(worker);
                }
            }
            Err(err) => {
                log::warn!("Failed to start Simple Voice Chat UDP worker: {err}");
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.worker_error = Some(err);
            }
        }
    }
}

impl Default for VoiceBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for VoiceBackend {
    fn on_play_login(&self, join: &ServerJoin) {
        self.audio_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.talk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_all();
        self.close_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.connected_sync_pending.store(false, Ordering::Release);
        let old_worker = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let old = Self::clear_session_and_take_worker(&mut state);
            state.join = Some(join.clone());
            // Fabric's ServerPlayNetworking rejects S2C packets until `minecraft:register`
            // announces the clientbound `voicechat:*` channels on this Play session.
            state.outbound.push_back(OutboundPayload {
                channel: REGISTER_CHANNEL.into(),
                data: register_channels_payload(),
            });
            state.outbound.push_back(OutboundPayload {
                channel: CHANNEL_REQUEST_SECRET.into(),
                data: RequestSecretPacket::current().encode(),
            });
            old
        };
        drop(old_worker);
        log::info!(
            "Requested Simple Voice Chat secret for {} (compat={})",
            join.address,
            crate::protocol::COMPATIBILITY_VERSION
        );
    }

    fn on_custom_payload(&self, channel: &str, data: &[u8]) {
        let decoded = match ClientboundVoicePacket::decode(channel, data) {
            Ok(Some(packet)) => packet,
            Ok(None) => return,
            Err(err) => {
                log::warn!("Malformed SVC packet on {channel}: {err}");
                return;
            }
        };

        match decoded {
            ClientboundVoicePacket::Secret(secret) => self.apply_secret(secret),
            ClientboundVoicePacket::PlayerState(player_state) => {
                self.config
                    .update(|cfg| cfg.remember_player(player_state.uuid, &player_state.name));
                if player_state.disconnected {
                    self.close_channels
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(player_state.uuid);
                    self.talk_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clear_speaking(player_state.uuid);
                }
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.player_states.insert(player_state.uuid, player_state);
            }
            ClientboundVoicePacket::PlayerStates(states) => {
                self.config.update(|cfg| {
                    for player_state in &states {
                        cfg.remember_player(player_state.uuid, &player_state.name);
                    }
                });
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.player_states.clear();
                for player_state in states {
                    state.player_states.insert(player_state.uuid, player_state);
                }
            }
            ClientboundVoicePacket::RemovePlayerState(uuid) => {
                self.close_channels
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(uuid);
                self.talk_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear_speaking(uuid);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.player_states.remove(&uuid);
            }
            ClientboundVoicePacket::AddGroup(group) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.groups.insert(group.id, group);
            }
            ClientboundVoicePacket::RemoveGroup(group_id) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.groups.remove(&group_id);
                if state.own_group == Some(group_id) {
                    state.own_group = None;
                }
            }
            ClientboundVoicePacket::JoinedGroup {
                group,
                wrong_password,
            } => {
                if wrong_password {
                    log::info!("Server rejected voice group password");
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.last_group_error = Some("Wrong group password".into());
                } else {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.own_group = group;
                    state.last_group_error = None;
                }
            }
            ClientboundVoicePacket::AddCategory(cat) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.categories.insert(cat.id.clone(), cat);
            }
            ClientboundVoicePacket::RemoveCategory(id) => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.categories.remove(&id);
            }
        }
    }

    fn tick(&self, send_payload: &mut dyn FnMut(OutboundPayload)) {
        if self.connected_sync_pending.swap(false, Ordering::AcqRel) {
            let disabled = self.config.snapshot().disabled;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.join.is_some() {
                state.outbound.push_back(OutboundPayload {
                    channel: CHANNEL_UPDATE_STATE.into(),
                    data: UpdateStatePacket { disabled }.encode(),
                });
            }
        }
        let drained: Vec<OutboundPayload> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.outbound.drain(..).collect()
        };
        for payload in drained {
            send_payload(payload);
        }
    }

    fn drain_audio(&self, out: &mut Vec<VoiceAudioFrame>) {
        let mut queue = self.audio_out.lock().unwrap_or_else(|e| e.into_inner());
        out.extend(queue.drain(..));
    }

    fn on_key_action(&self, action: &str) -> KeyOutcome {
        crate::ui::actions::handle_key_action(action)
    }

    fn set_held_keys(&self, ptt: bool, whisper: bool) {
        self.set_ptt_held(ptt);
        self.set_whispering(whisper);
    }

    fn on_command(&self, command: &str) -> Option<String> {
        crate::ui::commands::handle_command(self, command)
    }

    fn on_disconnect(&self) {
        self.audio_out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.talk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_all();
        self.close_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.connected_sync_pending.store(false, Ordering::Release);
        let old_worker = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Self::clear_session_and_take_worker(&mut state)
        };
        drop(old_worker);
    }
}

/// Mirrors SVC Java `InitializationData.parseAddress(voiceHost, serverIP, serverPort)`.
pub fn parse_address(
    voice_host: &str,
    server_ip: &str,
    server_port: i32,
) -> Result<(String, u16), String> {
    let mut ip = server_ip.to_owned();
    let mut port = u16::try_from(server_port)
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("invalid voice chat server port: {server_port}"))?;

    let trimmed = voice_host.trim();
    if trimmed.is_empty() {
        return Ok((ip, port));
    }

    if let Ok(parsed_port) = trimmed.parse::<i32>() {
        if let Some(valid_port) = u16::try_from(parsed_port).ok().filter(|&p| p > 0) {
            port = valid_port;
        } else {
            log::warn!("Invalid voice host port: {parsed_port}");
        }
        return Ok((ip, port));
    }

    let authority = trimmed
        .strip_prefix("voicechat://")
        .unwrap_or(trimmed)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");

    if let Some((host, opt_port)) = split_authority(authority) {
        if !host.is_empty() {
            ip = host.to_owned();
        }
        if let Some(p) = opt_port {
            port = p;
        }
    } else if !authority.is_empty() {
        log::warn!("Failed to parse voice_host: {voice_host:?}");
    }

    Ok((ip, port))
}

fn split_authority(authority: &str) -> Option<(&str, Option<u16>)> {
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let after = &rest[close + 1..];
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok().filter(|&p| p > 0)?;
        return Some((host, Some(port)));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        // Reject bare IPv6 without brackets (`::1`) from splitting into host/port.
        if host.contains(':') {
            return None;
        }
        if let Some(port) = port_str.parse::<u16>().ok().filter(|&p| p > 0) {
            return Some((host, Some(port)));
        }
        return None;
    }
    Some((authority, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_address_matches_java_initialization_data_cases() {
        assert_eq!(
            parse_address("", "127.0.0.1", 24454).unwrap(),
            ("127.0.0.1".into(), 24454)
        );
        assert_eq!(
            parse_address("24455", "192.168.1.5", 24454).unwrap(),
            ("192.168.1.5".into(), 24455)
        );
        // Invalid numeric port keeps original port per InitializationData.java.
        assert_eq!(
            parse_address("99999", "192.168.1.5", 24454).unwrap(),
            ("192.168.1.5".into(), 24454)
        );
        assert_eq!(
            parse_address("voice.example.com", "10.0.0.2", 24454).unwrap(),
            ("voice.example.com".into(), 24454)
        );
        assert_eq!(
            parse_address("voice.example.com:25000", "10.0.0.2", 24454).unwrap(),
            ("voice.example.com".into(), 25000)
        );
        assert_eq!(
            parse_address("[2001:db8::1]:25001", "10.0.0.2", 24454).unwrap(),
            ("2001:db8::1".into(), 25001)
        );
        assert_eq!(
            parse_address("[2001:db8::1]", "10.0.0.2", 24454).unwrap(),
            ("2001:db8::1".into(), 24454)
        );
        assert!(parse_address("", "127.0.0.1", 0).is_err());
    }

    #[test]
    fn play_login_queues_register_before_request_secret() {
        let backend = VoiceBackend::new();
        backend.on_play_login(&ServerJoin {
            peer_ip: Some("127.0.0.1".into()),
            address: "127.0.0.1:25565".into(),
            player_uuid: 1,
        });
        assert_eq!(backend.status(), VoiceStatus::AwaitingSecret);

        let mut sent = Vec::new();
        backend.tick(&mut |p| sent.push(p));
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].channel, REGISTER_CHANNEL);
        assert!(
            std::str::from_utf8(&sent[0].data)
                .unwrap()
                .contains("voicechat:secret")
        );
        assert_eq!(sent[1].channel, CHANNEL_REQUEST_SECRET);
        assert_eq!(sent[1].data, [0, 0, 0, 20]);

        backend.on_disconnect();
        assert_eq!(backend.status(), VoiceStatus::Disconnected);
    }

    #[test]
    fn group_lifecycle_player_states_and_disabled_sync_packets() {
        use crate::protocol::channels::{
            CHANNEL_ADD_GROUP, CHANNEL_JOINED_GROUP, CHANNEL_PLAYER_STATE, CHANNEL_PLAYER_STATES,
            encode_player_states,
        };
        use horizon_protocol::buf::Writer;

        let backend = VoiceBackend::new();
        backend.on_play_login(&ServerJoin {
            peer_ip: Some("127.0.0.1".into()),
            address: "127.0.0.1:25565".into(),
            player_uuid: 1,
        });
        let mut initial = Vec::new();
        backend.tick(&mut |p| initial.push(p));
        assert_eq!(initial.len(), 2);

        // Simulate server sending PlayerStates, replacing earlier map.
        let s1 = PlayerState {
            disabled: false,
            disconnected: false,
            uuid: 10,
            name: "Alice".into(),
            group: None,
        };
        backend.on_custom_payload(CHANNEL_PLAYER_STATES, &encode_player_states(&[s1]).unwrap());
        assert_eq!(backend.player_states().len(), 1);

        // Disconnected PlayerState queues channel close.
        let s1_disc = PlayerState {
            disabled: false,
            disconnected: true,
            uuid: 10,
            name: "Alice".into(),
            group: None,
        };
        backend.on_custom_payload(CHANNEL_PLAYER_STATE, &s1_disc.encode().unwrap());
        assert!(backend.player_state(10).unwrap().disconnected);
        assert_eq!(
            backend
                .close_channels
                .lock()
                .unwrap()
                .drain(..)
                .collect::<Vec<_>>(),
            vec![10]
        );

        // Create, join (wrong pw -> ok), leave group.
        let group = ClientGroup {
            id: 777,
            name: "Squad".into(),
            has_password: true,
            persistent: false,
            hidden: false,
            group_type: GroupType::Normal,
        };
        backend.on_custom_payload(CHANNEL_ADD_GROUP, &group.encode().unwrap());
        assert_eq!(backend.groups().len(), 1);

        backend
            .create_group("Alpha", Some("pw"), GroupType::Isolated)
            .unwrap();
        backend.join_group(777, Some("bad")).unwrap();
        backend.leave_group();
        let mut sent = Vec::new();
        backend.tick(&mut |p| sent.push(p));
        assert_eq!(sent[0].channel, CHANNEL_CREATE_GROUP);
        assert_eq!(sent[1].channel, CHANNEL_SET_GROUP);
        assert_eq!(sent[2].channel, CHANNEL_LEAVE_GROUP);

        // Wrong password notice + valid join.
        let mut w_bad = Writer::new();
        w_bad.bool(false);
        w_bad.bool(true);
        backend.on_custom_payload(CHANNEL_JOINED_GROUP, &w_bad.data);
        assert!(backend.last_group_error().is_some());
        assert!(backend.own_group().is_none());

        let mut w_ok = Writer::new();
        w_ok.bool(true);
        w_ok.uuid(777);
        w_ok.bool(false);
        backend.on_custom_payload(CHANNEL_JOINED_GROUP, &w_ok.data);
        assert!(backend.last_group_error().is_none());
        assert_eq!(backend.own_group().map(|g| g.id), Some(777));

        // Disabled toggle syncs UpdateStatePacket.
        assert!(backend.toggle_disabled());
        let mut sync = Vec::new();
        backend.tick(&mut |p| sync.push(p));
        assert_eq!(sync.len(), 1);
        assert_eq!(sync[0].channel, CHANNEL_UPDATE_STATE);
        assert_eq!(sync[0].data, [1]);
    }
}
