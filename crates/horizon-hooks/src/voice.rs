//! Voice chat integration hook between `horizon-client` (engine) and
//! `horizon-voicechat` (platform) without reversing layer dependencies.

use crate::{TooLate, registry::Registry};

/// A Minecraft Play serverbound `CustomPayload` queued by the voice client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundPayload {
    pub channel: String,
    pub data: Vec<u8>,
}

/// Server connection details supplied when entering Play on a remote server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerJoin {
    /// Resolved IP address of the TCP server socket when available.
    pub peer_ip: Option<String>,
    /// Raw server address string entered by the player (`host`, `host:port`, etc.).
    pub address: String,
    /// Local player's Minecraft profile UUID.
    pub player_uuid: u128,
}

/// Spatial behavior for a decoded voice frame queued for playback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VoiceSpace {
    /// Play centered without distance attenuation (group chat or spectating speaker).
    Centered,
    /// Play attached to the sender player/entity's world eye position.
    Player { distance: f32 },
    /// Play at fixed world coordinates.
    Location { position: [f64; 3], distance: f32 },
}

/// Decoded mono audio frame produced by the voice backend for engine playback.
#[derive(Debug, Clone)]
pub struct VoiceAudioFrame {
    pub channel_id: u128,
    pub sender_uuid: u128,
    pub samples: Vec<f32>,
    pub rate: u32,
    pub space: VoiceSpace,
    pub gain: f32,
}

/// Result of dispatching a registered voice action keybind press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    Ignored,
    Handled,
    OpenPage(&'static str),
}

/// Extension trait implemented by `horizon-voicechat` and registered from `horizon-game`.
pub trait Backend: Send + Sync {
    /// Called after receiving `ClientboundLoginPacket` on a remote server.
    fn on_play_login(&self, join: &ServerJoin);

    /// Called when a `voicechat:*` `CustomPayload` arrives from the server.
    fn on_custom_payload(&self, channel: &str, data: &[u8]);

    /// Called once per game tick while connected to flush queued TCP payloads.
    fn tick(&self, send_payload: &mut dyn FnMut(OutboundPayload));

    /// Drains ready decoded voice frames for 3D audio mixing.
    fn drain_audio(&self, _out: &mut Vec<VoiceAudioFrame>) {}

    /// Handles a bound key action press while playing on an external server.
    fn on_key_action(&self, _action: &str) -> KeyOutcome {
        KeyOutcome::Ignored
    }

    /// Updates continuous held keys (`push_to_talk`, `whisper`) while `Screen::Playing` is active.
    fn set_held_keys(&self, _ptt: bool, _whisper: bool) {}

    /// Handles client-side `/voice ...` commands; `Some(reply)` consumes the command locally.
    fn on_command(&self, _command: &str) -> Option<String> {
        None
    }

    /// Called when leaving the server or entering configuration (`StartConfiguration`).
    fn on_disconnect(&self);
}

static BACKENDS: Registry<dyn Backend> = Registry::new();

/// Registers a voice backend before the engine starts dispatching hooks.
pub fn register(backend: &'static dyn Backend) -> Result<(), TooLate> {
    BACKENDS.register(backend)
}

pub(crate) fn all() -> &'static [&'static dyn Backend] {
    BACKENDS.all()
}

/// Engine-only entry points called by `horizon-client`.
pub mod engine {
    use super::*;

    /// Seals the voice backend registry.
    pub fn seal() {
        super::all();
    }

    /// Notifies registered voice backends that Play login completed on an external server.
    pub fn on_play_login(join: &ServerJoin) {
        for backend in super::all() {
            backend.on_play_login(join);
        }
    }

    /// Dispatches an incoming `voicechat:*` server plugin payload.
    pub fn on_custom_payload(channel: &str, data: &[u8]) {
        for backend in super::all() {
            backend.on_custom_payload(channel, data);
        }
    }

    /// Ticks registered voice backends and passes any outbound plugin payloads to `send_payload`.
    pub fn tick(mut send_payload: impl FnMut(OutboundPayload)) {
        for backend in super::all() {
            backend.tick(&mut send_payload);
        }
    }

    /// Drains ready decoded audio frames from registered voice backends.
    pub fn drain_audio(out: &mut Vec<VoiceAudioFrame>) {
        for backend in super::all() {
            backend.drain_audio(out);
        }
    }

    /// Dispatches a bound key action press while playing on a remote server.
    pub fn on_key_action(action: &str) -> KeyOutcome {
        for backend in super::all() {
            match backend.on_key_action(action) {
                KeyOutcome::Ignored => continue,
                outcome => return outcome,
            }
        }
        KeyOutcome::Ignored
    }

    /// Updates held state of continuous voice keys (`ptt`, `whisper`).
    pub fn set_held_keys(ptt: bool, whisper: bool) {
        for backend in super::all() {
            backend.set_held_keys(ptt, whisper);
        }
    }

    /// Attempts to handle a typed chat command locally (`Some(reply)` intercepts it).
    pub fn on_command(command: &str) -> Option<String> {
        for backend in super::all() {
            if let Some(reply) = backend.on_command(command) {
                return Some(reply);
            }
        }
        None
    }

    /// Notifies registered voice backends that the server session disconnected or reconfigured.
    pub fn on_disconnect() {
        for backend in super::all() {
            backend.on_disconnect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct RecordingBackend(Mutex<Vec<&'static str>>);

    impl Backend for RecordingBackend {
        fn on_play_login(&self, _join: &ServerJoin) {
            self.0.lock().unwrap().push("login");
        }

        fn on_custom_payload(&self, _channel: &str, _data: &[u8]) {
            self.0.lock().unwrap().push("payload");
        }

        fn tick(&self, send_payload: &mut dyn FnMut(OutboundPayload)) {
            self.0.lock().unwrap().push("tick");
            send_payload(OutboundPayload {
                channel: "voicechat:request_secret".into(),
                data: vec![0, 0, 0, 20],
            });
        }

        fn on_disconnect(&self) {
            self.0.lock().unwrap().push("disconnect");
        }
    }

    #[test]
    fn voice_backend_registration_dispatches_and_seals() {
        static BACKEND: RecordingBackend = RecordingBackend(Mutex::new(Vec::new()));
        assert_eq!(register(&BACKEND), Ok(()));

        engine::on_play_login(&ServerJoin {
            peer_ip: Some("127.0.0.1".into()),
            address: "127.0.0.1:25565".into(),
            player_uuid: 1,
        });
        engine::on_custom_payload("voicechat:secret", &[]);
        let mut sent = Vec::new();
        engine::tick(|p| sent.push(p));
        engine::on_disconnect();

        assert_eq!(
            *BACKEND.0.lock().unwrap(),
            vec!["login", "payload", "tick", "disconnect"]
        );
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].channel, "voicechat:request_secret");
        assert_eq!(register(&BACKEND), Err(TooLate));
    }
}
