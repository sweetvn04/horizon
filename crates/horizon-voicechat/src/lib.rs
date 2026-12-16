//! Simple Voice Chat client integration for Horizon.
//!
//! Milestone 1 provides the 48 kHz mono audio pipeline: microphone capture,
//! resampling, RNNoise denoising, VAD/PTT gating, Opus coding, and jitter
//! buffering.
//! Milestone 2 adds the wire protocol, AES-128-GCM cipher, and UDP handshake.
#![forbid(unsafe_code)]

pub mod audio;
pub mod config;
pub mod net;
pub mod protocol;
pub mod ui;

use std::sync::{Arc, OnceLock};

/// Standard voice sampling rate in Hz expected by Opus and RNNoise.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per 20 ms voice frame at [`SAMPLE_RATE`].
pub const FRAME_SAMPLES: usize = 960;
/// Frame duration in milliseconds.
pub const FRAME_DURATION_MS: u32 = 20;
/// Samples per 10 ms RNNoise block at [`SAMPLE_RATE`].
pub const RNNOISE_FRAME_SAMPLES: usize = 480;

static VOICE_BACKEND: OnceLock<net::VoiceBackend> = OnceLock::new();
static VOICE_SETTINGS_STORE: OnceLock<config::VoiceSettingsStore> = OnceLock::new();

pub(crate) fn backend() -> &'static net::VoiceBackend {
    VOICE_BACKEND.get_or_init(net::VoiceBackend::new)
}

/// Registers Horizon's Simple Voice Chat hooks and persistent settings store.
///
/// Must be called from `horizon-game` before `horizon_client` seals hook registries.
pub fn register() {
    let backend = backend();
    if let Err(err) = horizon_hooks::voice::register(backend) {
        log::warn!("Failed to register Simple Voice Chat backend: {err}");
    }
    let store = VOICE_SETTINGS_STORE.get_or_init(|| config::VoiceSettingsStore {
        config: Arc::clone(backend.config()),
    });
    if let Err(err) = horizon_hooks::settings::register(store) {
        log::warn!("Failed to register Simple Voice Chat settings store: {err}");
    }
    ui::register();
}
