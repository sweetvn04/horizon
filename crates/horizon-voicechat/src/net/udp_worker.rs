//! Background UDP worker handling SVC authentication, connection check, and keepalives.

use std::{
    collections::VecDeque,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use horizon_hooks::voice::VoiceAudioFrame;

use super::tx_worker::{MicControls, MicTxWorker};
use crate::{
    audio::{playback::VoicePlayback, talk::TalkCache},
    config::VoiceConfigHandle,
    protocol::{
        AuthenticatePacket, MAX_UDP_PACKET_SIZE, UdpPacket, VoiceCodec, VoiceSecret,
        decode_server_packet, encode_client_packet,
    },
};

const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const SOCKET_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const MAX_QUEUED_OUTPUT_FRAMES: usize = 256;

/// Lifecycle state of the authenticated UDP voice tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ConnectionPhase {
    Connecting = 0,
    Authenticating = 1,
    CheckingConnection = 2,
    Connected = 3,
    TimedOut = 4,
    Stopped = 5,
}

impl ConnectionPhase {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Connecting,
            1 => Self::Authenticating,
            2 => Self::CheckingConnection,
            3 => Self::Connected,
            4 => Self::TimedOut,
            _ => Self::Stopped,
        }
    }
}

/// Parameters required to start a [`UdpWorker`] after receiving `voicechat:secret`.
#[derive(Clone)]
pub struct UdpWorkerConfig {
    pub host: String,
    pub port: u16,
    pub player_uuid: u128,
    pub secret: VoiceSecret,
    pub keep_alive_ms: i32,
    pub codec: VoiceCodec,
    pub mtu_size: i32,
    pub enable_mic: bool,
    pub controls: Arc<MicControls>,
    pub config: Arc<VoiceConfigHandle>,
    pub talk_cache: Arc<Mutex<TalkCache>>,
    pub close_channels: Arc<Mutex<Vec<u128>>>,
    pub connected_sync_pending: Arc<AtomicBool>,
    pub audio_out: Arc<Mutex<VecDeque<VoiceAudioFrame>>>,
}

/// Shared observable state updated by the UDP worker thread.
pub struct UdpWorkerState {
    phase: AtomicU8,
    last_error: Mutex<Option<String>>,
}

impl UdpWorkerState {
    fn new(initial: ConnectionPhase) -> Self {
        Self {
            phase: AtomicU8::new(initial as u8),
            last_error: Mutex::new(None),
        }
    }

    pub fn phase(&self) -> ConnectionPhase {
        ConnectionPhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_phase(&self, phase: ConnectionPhase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    fn set_error(&self, err: String) {
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
    }
}

/// Owns the background UDP RX and optional mic TX threads; dropping signals shutdown and joins both.
pub struct UdpWorker {
    stop: Arc<AtomicBool>,
    state: Arc<UdpWorkerState>,
    tx_worker: Option<MicTxWorker>,
    handle: Option<JoinHandle<()>>,
}

impl UdpWorker {
    /// Resolves `(config.host, config.port)`, connects an OS UDP socket, and starts RX/TX loops.
    pub fn start(config: UdpWorkerConfig) -> Result<Self, String> {
        let target = resolve_udp_target(&config.host, config.port)?;
        let socket = bind_and_connect(target)?;
        socket
            .set_read_timeout(Some(SOCKET_POLL_TIMEOUT))
            .map_err(|e| format!("failed to configure UDP timeout: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(UdpWorkerState::new(ConnectionPhase::Authenticating));

        let tx_worker = if config.enable_mic {
            let tx_socket = socket
                .try_clone()
                .map_err(|e| format!("failed to clone UDP socket for TX thread: {e}"))?;
            Some(MicTxWorker::start(
                tx_socket,
                config.player_uuid,
                config.secret.clone(),
                config.codec,
                config.mtu_size,
                Arc::clone(&state),
                Arc::clone(&config.controls),
                Arc::clone(&stop),
            )?)
        } else {
            None
        };

        let stop_thread = Arc::clone(&stop);
        let state_thread = Arc::clone(&state);

        let handle = thread::Builder::new()
            .name("horizon-voice-udp".into())
            .spawn(move || run_worker(socket, target, config, stop_thread, state_thread))
            .map_err(|e| format!("failed to spawn voice UDP thread: {e}"))?;

        Ok(Self {
            stop,
            state,
            tx_worker,
            handle: Some(handle),
        })
    }

    /// Current connection phase of the UDP worker.
    pub fn phase(&self) -> ConnectionPhase {
        self.state.phase()
    }

    /// Last non-fatal or fatal error string recorded by the worker, if any.
    pub fn last_error(&self) -> Option<String> {
        self.state.last_error()
    }

    /// Signals the background thread to exit without waiting (used before join).
    pub fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for UdpWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        drop(self.tx_worker.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn resolve_udp_target(host: &str, port: u16) -> Result<SocketAddr, String> {
    let mut addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve voice server {host}:{port}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "voice server {host}:{port} resolved to no addresses"
        ));
    }
    // Prefer IPv4 when both v4/v6 resolve, matching typical Minecraft/SVC dual-stack server bindings.
    addrs.sort_by_key(|a| u8::from(a.is_ipv6()));
    Ok(addrs[0])
}

fn bind_and_connect(target: SocketAddr) -> Result<UdpSocket, String> {
    let bind_addr = match target {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let socket = UdpSocket::bind(bind_addr)
        .map_err(|e| format!("failed to bind UDP socket on {bind_addr}: {e}"))?;
    socket
        .connect(target)
        .map_err(|e| format!("failed to connect UDP socket to {target}: {e}"))?;
    Ok(socket)
}

fn run_worker(
    socket: UdpSocket,
    target: SocketAddr,
    config: UdpWorkerConfig,
    stop: Arc<AtomicBool>,
    state: Arc<UdpWorkerState>,
) {
    log::info!("Connecting Simple Voice Chat UDP to {target}");

    let keep_alive_timeout =
        Duration::from_millis(u64::try_from(config.keep_alive_ms.max(100)).unwrap_or(1000) * 10);

    let mut authenticated = false;
    let mut connection_checked = false;
    let mut last_keep_alive = Instant::now();
    let mut last_maintain = Instant::now();
    let mut last_auth_send: Option<Instant> = None;
    let mut last_check_send: Option<Instant> = None;
    let mut playback = VoicePlayback::new();
    let mut drained_batch = Vec::new();
    let mut recv_buf = [0u8; MAX_UDP_PACKET_SIZE];

    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();

        if now.duration_since(last_maintain) >= Duration::from_millis(50) {
            if let Ok(mut to_close) = config.close_channels.try_lock() {
                for id in to_close.drain(..) {
                    playback.remove_channel(id);
                }
            }
            if config.controls.disabled.load(Ordering::Acquire) {
                playback.clear();
                config
                    .talk_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear_all();
            } else {
                playback.maintain(now, &|sender, cat| config.config.resolve_gain(sender, cat));
                config
                    .talk_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .prune(now);
                flush_playback_to_queue(&mut playback, &mut drained_batch, &config.audio_out);
            }
            last_maintain = now;
        }

        if !authenticated {
            if last_auth_send.is_none_or(|t| now.duration_since(t) >= RETRY_INTERVAL) {
                log::debug!("Sending SVC UDP Authenticate packet");
                send_udp(
                    &socket,
                    &config,
                    &state,
                    &UdpPacket::Authenticate(AuthenticatePacket {
                        player_uuid: config.player_uuid,
                        secret: *config.secret.as_bytes(),
                    }),
                );
                last_auth_send = Some(now);
            }
        } else if !connection_checked
            && last_check_send.is_none_or(|t| now.duration_since(t) >= RETRY_INTERVAL)
        {
            log::debug!("Sending SVC UDP ConnectionCheck packet");
            send_udp(&socket, &config, &state, &UdpPacket::ConnectionCheck);
            last_check_send = Some(now);
        }

        if authenticated && now.duration_since(last_keep_alive) >= keep_alive_timeout {
            log::warn!(
                "Simple Voice Chat UDP keep-alive timed out after {} ms",
                keep_alive_timeout.as_millis()
            );
            state.set_error("voice UDP keep-alive timeout".into());
            state.set_phase(ConnectionPhase::TimedOut);
            return;
        }

        match socket.recv(&mut recv_buf) {
            Ok(len) => match decode_server_packet(&recv_buf[..len], &config.secret) {
                Ok(packet) => match packet {
                    UdpPacket::AuthenticateAck => {
                        if !authenticated {
                            authenticated = true;
                            last_keep_alive = Instant::now();
                            state.set_phase(ConnectionPhase::CheckingConnection);
                            log::info!("Simple Voice Chat UDP authenticated");
                            send_udp(&socket, &config, &state, &UdpPacket::ConnectionCheck);
                            last_check_send = Some(Instant::now());
                        }
                    }
                    UdpPacket::ConnectionCheckAck => {
                        if !connection_checked {
                            connection_checked = true;
                            last_keep_alive = Instant::now();
                            config.connected_sync_pending.store(true, Ordering::Release);
                            state.set_phase(ConnectionPhase::Connected);
                            log::info!("Simple Voice Chat UDP connection validated");
                        }
                    }
                    UdpPacket::KeepAlive => {
                        last_keep_alive = Instant::now();
                        send_udp(&socket, &config, &state, &UdpPacket::KeepAlive);
                    }
                    UdpPacket::Ping(ping) => {
                        log::debug!("Echoing SVC UDP Ping id={:032x}", ping.id);
                        send_udp(&socket, &config, &state, &UdpPacket::Ping(ping));
                    }
                    UdpPacket::PlayerSound(_)
                    | UdpPacket::GroupSound(_)
                    | UdpPacket::LocationSound(_) => {
                        if !config.controls.disabled.load(Ordering::Acquire) {
                            handle_sound_packet(packet, &config, &mut playback, &mut drained_batch);
                        }
                    }
                    UdpPacket::Mic(_) | UdpPacket::Authenticate(_) | UdpPacket::ConnectionCheck => {
                        log::debug!(
                            "Ignoring unexpected clientbound UDP packet id={}",
                            packet.packet_id()
                        );
                    }
                },
                Err(err) => {
                    log::debug!("Failed to decode incoming SVC UDP packet ({len}B): {err}");
                }
            },
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => {
                if !stop.load(Ordering::Acquire) {
                    log::debug!("SVC UDP recv error: {err}");
                    state.set_error(err.to_string());
                }
            }
        }
    }

    state.set_phase(ConnectionPhase::Stopped);
    log::info!("Simple Voice Chat UDP worker stopped");
}

fn handle_sound_packet(
    packet: UdpPacket,
    config: &UdpWorkerConfig,
    playback: &mut VoicePlayback,
    drained_batch: &mut Vec<VoiceAudioFrame>,
) {
    let now = Instant::now();
    let mut talk = config.talk_cache.lock().unwrap_or_else(|e| e.into_inner());
    match packet {
        UdpPacket::PlayerSound(pkt) => {
            let gain = config
                .config
                .resolve_gain(pkt.sender, pkt.category.as_deref());
            playback.push_player_sound(pkt, gain, now, &mut talk);
        }
        UdpPacket::GroupSound(pkt) => {
            let gain = config
                .config
                .resolve_gain(pkt.sender, pkt.category.as_deref());
            playback.push_group_sound(pkt, gain, now, &mut talk);
        }
        UdpPacket::LocationSound(pkt) => {
            let gain = config
                .config
                .resolve_gain(pkt.sender, pkt.category.as_deref());
            playback.push_location_sound(pkt, gain, now, &mut talk);
        }
        _ => return,
    }
    drop(talk);
    flush_playback_to_queue(playback, drained_batch, &config.audio_out);
}

fn flush_playback_to_queue(
    playback: &mut VoicePlayback,
    scratch: &mut Vec<VoiceAudioFrame>,
    audio_out: &Arc<Mutex<VecDeque<VoiceAudioFrame>>>,
) {
    scratch.clear();
    playback.drain_ready(scratch);
    if scratch.is_empty() {
        return;
    }
    let mut out = audio_out.lock().unwrap_or_else(|e| e.into_inner());
    for frame in scratch.drain(..) {
        while out.len() >= MAX_QUEUED_OUTPUT_FRAMES {
            out.pop_front();
        }
        out.push_back(frame);
    }
}

fn send_udp(
    socket: &UdpSocket,
    config: &UdpWorkerConfig,
    state: &UdpWorkerState,
    packet: &UdpPacket,
) {
    match encode_client_packet(config.player_uuid, &config.secret, packet) {
        Ok(datagram) => {
            if let Err(err) = socket.send(&datagram) {
                log::debug!("Failed sending SVC UDP packet: {err}");
                state.set_error(err.to_string());
            }
        }
        Err(err) => {
            log::warn!("Failed encoding SVC UDP packet: {err}");
            state.set_error(err.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PingPacket;
    use horizon_protocol::buf::Writer;

    fn encode_mock_server_envelope(secret: &VoiceSecret, packet: &UdpPacket) -> Vec<u8> {
        let inner = packet.encode_inner().unwrap();
        let encrypted = secret.encrypt(&inner).unwrap();
        let mut w = Writer::new();
        w.u8(crate::protocol::MAGIC_BYTE);
        w.byte_array(&encrypted);
        w.data
    }

    fn decode_mock_client_envelope(datagram: &[u8], secret: &VoiceSecret) -> (u128, UdpPacket) {
        let mut r = horizon_protocol::buf::Reader::new(datagram);
        assert_eq!(r.u8().unwrap(), crate::protocol::MAGIC_BYTE);
        let uuid = r.uuid().unwrap();
        let encrypted = r.byte_array(MAX_UDP_PACKET_SIZE).unwrap();
        assert_eq!(r.remaining(), 0);
        let plaintext = secret.decrypt(&encrypted).unwrap();
        (uuid, UdpPacket::decode_inner(&plaintext).unwrap())
    }

    #[test]
    fn worker_completes_auth_connection_check_keepalive_and_ping_over_loopback() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let server_addr = server_sock.local_addr().unwrap();

        let secret = VoiceSecret::generate();
        let uuid = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;

        let worker = UdpWorker::start(UdpWorkerConfig {
            host: server_addr.ip().to_string(),
            port: server_addr.port(),
            player_uuid: uuid,
            secret: secret.clone(),
            keep_alive_ms: 1000,
            codec: VoiceCodec::Voip,
            mtu_size: 1024,
            enable_mic: false,
            controls: Arc::new(MicControls::new()),
            config: Arc::new(VoiceConfigHandle::new()),
            talk_cache: Arc::new(Mutex::new(TalkCache::new())),
            close_channels: Arc::new(Mutex::new(Vec::new())),
            connected_sync_pending: Arc::new(AtomicBool::new(false)),
            audio_out: Arc::new(Mutex::new(VecDeque::new())),
        })
        .unwrap();

        let mut buf = [0u8; MAX_UDP_PACKET_SIZE];
        let (len, peer) = server_sock.recv_from(&mut buf).unwrap();
        let (got_uuid, pkt) = decode_mock_client_envelope(&buf[..len], &secret);
        assert_eq!(got_uuid, uuid);
        assert_eq!(
            pkt,
            UdpPacket::Authenticate(AuthenticatePacket {
                player_uuid: uuid,
                secret: *secret.as_bytes(),
            })
        );

        let ack = encode_mock_server_envelope(&secret, &UdpPacket::AuthenticateAck);
        server_sock.send_to(&ack, peer).unwrap();

        let (len, _) = server_sock.recv_from(&mut buf).unwrap();
        let (_, pkt) = decode_mock_client_envelope(&buf[..len], &secret);
        assert_eq!(pkt, UdpPacket::ConnectionCheck);

        let check_ack = encode_mock_server_envelope(&secret, &UdpPacket::ConnectionCheckAck);
        server_sock.send_to(&check_ack, peer).unwrap();

        // Wait briefly for worker state transition to Connected.
        let deadline = Instant::now() + Duration::from_secs(2);
        while worker.phase() != ConnectionPhase::Connected && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(worker.phase(), ConnectionPhase::Connected);

        // Verify KeepAlive echo.
        let ka = encode_mock_server_envelope(&secret, &UdpPacket::KeepAlive);
        server_sock.send_to(&ka, peer).unwrap();
        let (len, _) = server_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            decode_mock_client_envelope(&buf[..len], &secret).1,
            UdpPacket::KeepAlive
        );

        // Verify Ping echo.
        let ping = PingPacket {
            id: 0xABCD,
            timestamp: 123_456_789,
        };
        let ping_wire = encode_mock_server_envelope(&secret, &UdpPacket::Ping(ping));
        server_sock.send_to(&ping_wire, peer).unwrap();
        let (len, _) = server_sock.recv_from(&mut buf).unwrap();
        assert_eq!(
            decode_mock_client_envelope(&buf[..len], &secret).1,
            UdpPacket::Ping(ping)
        );

        drop(worker);
    }

    #[test]
    fn worker_decodes_incoming_player_sound_over_loopback() {
        use crate::{
            FRAME_SAMPLES, SAMPLE_RATE,
            audio::codec::{DEFAULT_BITRATE_BPS, VoiceEncoder},
            protocol::PlayerSoundPacket,
        };
        use horizon_hooks::voice::VoiceSpace;

        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let server_addr = server_sock.local_addr().unwrap();

        let secret = VoiceSecret::generate();
        let uuid = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff01;
        let audio_out = Arc::new(Mutex::new(VecDeque::new()));

        let worker = UdpWorker::start(UdpWorkerConfig {
            host: server_addr.ip().to_string(),
            port: server_addr.port(),
            player_uuid: uuid,
            secret: secret.clone(),
            keep_alive_ms: 1000,
            codec: VoiceCodec::Voip,
            mtu_size: 1024,
            enable_mic: false,
            controls: Arc::new(MicControls::new()),
            config: Arc::new(VoiceConfigHandle::new()),
            talk_cache: Arc::new(Mutex::new(TalkCache::new())),
            close_channels: Arc::new(Mutex::new(Vec::new())),
            connected_sync_pending: Arc::new(AtomicBool::new(false)),
            audio_out: Arc::clone(&audio_out),
        })
        .unwrap();

        let mut buf = [0u8; MAX_UDP_PACKET_SIZE];
        let (_, peer) = server_sock.recv_from(&mut buf).unwrap();
        server_sock
            .send_to(
                &encode_mock_server_envelope(&secret, &UdpPacket::AuthenticateAck),
                peer,
            )
            .unwrap();
        let _ = server_sock.recv_from(&mut buf).unwrap();
        server_sock
            .send_to(
                &encode_mock_server_envelope(&secret, &UdpPacket::ConnectionCheckAck),
                peer,
            )
            .unwrap();

        let mut enc = VoiceEncoder::new(DEFAULT_BITRATE_BPS).unwrap();
        let tone: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| {
            (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SAMPLE_RATE as f32).sin() * 0.3
        });

        for seq in 0..2 {
            let pkt = UdpPacket::PlayerSound(PlayerSoundPacket {
                channel_id: 77,
                sender: 88,
                data: enc.encode_vec(&tone).unwrap(),
                sequence_number: seq,
                distance: 32.0,
                whispering: false,
                category: None,
            });
            server_sock
                .send_to(&encode_mock_server_envelope(&secret, &pkt), peer)
                .unwrap();
        }
        // Flush marker.
        let flush = UdpPacket::PlayerSound(PlayerSoundPacket {
            channel_id: 77,
            sender: 88,
            data: Vec::new(),
            sequence_number: 2,
            distance: 32.0,
            whispering: false,
            category: None,
        });
        server_sock
            .send_to(&encode_mock_server_envelope(&secret, &flush), peer)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while audio_out.lock().unwrap().len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let frames: Vec<_> = audio_out.lock().unwrap().drain(..).collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].channel_id, 77);
        assert_eq!(frames[0].sender_uuid, 88);
        assert_eq!(frames[0].samples.len(), FRAME_SAMPLES);
        assert!(
            matches!(frames[0].space, VoiceSpace::Player { distance } if (distance - 32.0).abs() < 1e-6)
        );

        drop(worker);
    }
}
