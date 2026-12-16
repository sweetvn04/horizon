//! Persistent settings and per-player / per-category volume map via `horizon_hooks::settings::Store`.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use horizon_hooks::settings::Store;

use crate::{audio::dsp::VoiceMode, net::tx_worker::MicControls};

/// Settings file written inside the active game directory alongside `options.txt`.
pub const SETTINGS_FILE: &str = "horizon-voicechat.txt";

const KEY_PREFIX: &str = "voice.";
const KEY_MASTER_VOLUME: &str = "voice.master_volume";
const KEY_MIC_GAIN: &str = "voice.mic_gain";
const KEY_DENOISE: &str = "voice.denoise";
const KEY_MODE: &str = "voice.mode";
const KEY_VAD_THRESHOLD: &str = "voice.vad_threshold";
const KEY_MUTED: &str = "voice.muted";
const KEY_DISABLED: &str = "voice.disabled";
const KEY_INPUT_DEVICE: &str = "voice.input_device";
const PREFIX_PLAYER_VOLUME: &str = "voice.player_volume.";
const PREFIX_CATEGORY_VOLUME: &str = "voice.category_volume.";
const PREFIX_PLAYER_NAME: &str = "voice.player_name.";

/// User-configurable settings and persistent volume overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSettings {
    pub master_volume: f32,
    pub mic_gain: f32,
    pub denoise: bool,
    pub mode: VoiceMode,
    pub vad_threshold_db: f32,
    pub muted: bool,
    pub disabled: bool,
    pub input_device: Option<String>,
    pub player_volumes: HashMap<u128, f32>,
    pub category_volumes: HashMap<String, f32>,
    pub known_players: HashMap<u128, String>,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            master_volume: 1.0,
            mic_gain: 1.0,
            denoise: true,
            mode: VoiceMode::VoiceActivation,
            vad_threshold_db: -45.0,
            muted: false,
            disabled: false,
            input_device: None,
            player_volumes: HashMap::new(),
            category_volumes: HashMap::new(),
            known_players: HashMap::new(),
        }
    }
}

impl VoiceSettings {
    /// Resolves total linear playback multiplier matching SVC's `AudioChannel.java`.
    pub fn resolve_gain(&self, sender_uuid: u128, category: Option<&str>) -> f32 {
        let is_known_player = self.known_players.contains_key(&sender_uuid)
            || self.player_volumes.contains_key(&sender_uuid);
        let channel_volume = if is_known_player {
            self.player_volumes
                .get(&sender_uuid)
                .copied()
                .unwrap_or(1.0)
        } else if let Some(cat) = category {
            self.category_volumes.get(cat).copied().unwrap_or(1.0)
        } else {
            self.category_volumes.get("other").copied().unwrap_or(1.0)
        };
        (self.master_volume * channel_volume).clamp(0.0, 4.0)
    }

    pub fn player_volume(&self, uuid: u128) -> f32 {
        self.player_volumes.get(&uuid).copied().unwrap_or(1.0)
    }

    pub fn set_player_volume(&mut self, uuid: u128, volume: f32) {
        let v = clamp_volume(volume);
        if (v - 1.0).abs() < 1e-4 {
            self.player_volumes.remove(&uuid);
        } else {
            self.player_volumes.insert(uuid, v);
        }
    }

    pub fn set_category_volume(&mut self, id: &str, volume: f32) {
        let v = clamp_volume(volume);
        if (v - 1.0).abs() < 1e-4 {
            self.category_volumes.remove(id);
        } else {
            self.category_volumes.insert(id.to_owned(), v);
        }
    }

    pub fn remember_player(&mut self, uuid: u128, name: &str) {
        let clean = sanitize_value(name);
        if !clean.is_empty() {
            self.known_players.insert(uuid, clean);
        }
    }

    /// Pushes current settings into lock-free [`MicControls`] atomics.
    pub fn sync_controls(&self, controls: &MicControls) {
        controls
            .disabled
            .store(self.disabled, std::sync::atomic::Ordering::Release);
        controls
            .muted
            .store(self.muted, std::sync::atomic::Ordering::Release);
        controls
            .denoise
            .store(self.denoise, std::sync::atomic::Ordering::Release);
        controls.mode.store(
            match self.mode {
                VoiceMode::VoiceActivation => 0,
                VoiceMode::PushToTalk => 1,
            },
            std::sync::atomic::Ordering::Release,
        );
        controls.vad_threshold_db_x10.store(
            (self.vad_threshold_db * 10.0).round() as i32,
            std::sync::atomic::Ordering::Release,
        );
        controls.mic_gain_x100.store(
            (self.mic_gain * 100.0).round() as u32,
            std::sync::atomic::Ordering::Release,
        );
        controls.set_desired_device(self.input_device.clone());
    }

    pub fn load_line(&mut self, key: &str, value: &str) {
        let parse_bool = |cur: bool| match value {
            "true" => true,
            "false" => false,
            _ => cur,
        };
        let parse_f32 = |cur: f32| {
            value
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .unwrap_or(cur)
        };

        match key {
            KEY_MASTER_VOLUME => self.master_volume = parse_f32(self.master_volume).clamp(0.0, 2.0),
            KEY_MIC_GAIN => self.mic_gain = parse_f32(self.mic_gain).clamp(0.0, 4.0),
            KEY_DENOISE => self.denoise = parse_bool(self.denoise),
            KEY_MODE => {
                self.mode = match value {
                    "ptt" => VoiceMode::PushToTalk,
                    "vad" => VoiceMode::VoiceActivation,
                    _ => self.mode,
                };
            }
            KEY_VAD_THRESHOLD => {
                self.vad_threshold_db = parse_f32(self.vad_threshold_db).clamp(-127.0, 0.0)
            }
            KEY_MUTED => self.muted = parse_bool(self.muted),
            KEY_DISABLED => self.disabled = parse_bool(self.disabled),
            KEY_INPUT_DEVICE => {
                let clean = sanitize_value(value);
                self.input_device = (!clean.is_empty()).then_some(clean);
            }
            _ => {
                if let Some(hex) = key.strip_prefix(PREFIX_PLAYER_VOLUME) {
                    if let Ok(uuid) = u128::from_str_radix(hex, 16)
                        && let Ok(vol) = value.parse::<f32>()
                        && vol.is_finite()
                    {
                        self.set_player_volume(uuid, vol);
                    }
                } else if let Some(cat) = key.strip_prefix(PREFIX_CATEGORY_VOLUME) {
                    if !cat.is_empty()
                        && let Ok(vol) = value.parse::<f32>()
                        && vol.is_finite()
                    {
                        self.set_category_volume(cat, vol);
                    }
                } else if let Some(hex) = key.strip_prefix(PREFIX_PLAYER_NAME)
                    && let Ok(uuid) = u128::from_str_radix(hex, 16)
                {
                    self.remember_player(uuid, value);
                }
            }
        }
    }

    pub fn save_lines(&self, line: &mut dyn FnMut(&str, &str)) {
        line(KEY_MASTER_VOLUME, &format!("{:.3}", self.master_volume));
        line(KEY_MIC_GAIN, &format!("{:.3}", self.mic_gain));
        line(KEY_DENOISE, if self.denoise { "true" } else { "false" });
        line(
            KEY_MODE,
            match self.mode {
                VoiceMode::VoiceActivation => "vad",
                VoiceMode::PushToTalk => "ptt",
            },
        );
        line(KEY_VAD_THRESHOLD, &format!("{:.1}", self.vad_threshold_db));
        line(KEY_MUTED, if self.muted { "true" } else { "false" });
        line(KEY_DISABLED, if self.disabled { "true" } else { "false" });
        if let Some(dev) = &self.input_device {
            let clean = sanitize_value(dev);
            if !clean.is_empty() {
                line(KEY_INPUT_DEVICE, &clean);
            }
        }

        let mut player_vols: Vec<_> = self.player_volumes.iter().collect();
        player_vols.sort_by_key(|(uuid, _)| **uuid);
        for (uuid, vol) in player_vols {
            line(
                &format!("{PREFIX_PLAYER_VOLUME}{uuid:032x}"),
                &format!("{vol:.3}"),
            );
        }

        let mut cat_vols: Vec<_> = self.category_volumes.iter().collect();
        cat_vols.sort_by_key(|(a, _)| *a);
        for (cat, vol) in cat_vols {
            line(
                &format!("{PREFIX_CATEGORY_VOLUME}{cat}"),
                &format!("{vol:.3}"),
            );
        }

        let mut names: Vec<_> = self.known_players.iter().collect();
        names.sort_by_key(|(uuid, _)| **uuid);
        for (uuid, name) in names {
            line(&format!("{PREFIX_PLAYER_NAME}{uuid:032x}"), name);
        }
    }
}

/// Thread-safe handle wrapping persistent [`VoiceSettings`] + [`MicControls`].
pub struct VoiceConfigHandle {
    settings: RwLock<VoiceSettings>,
    controls: Arc<MicControls>,
}

impl Default for VoiceConfigHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceConfigHandle {
    pub fn new() -> Self {
        let settings = VoiceSettings::default();
        let controls = Arc::new(MicControls::new());
        settings.sync_controls(&controls);
        Self {
            settings: RwLock::new(settings),
            controls,
        }
    }

    pub fn controls(&self) -> &Arc<MicControls> {
        &self.controls
    }

    pub fn snapshot(&self) -> VoiceSettings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn resolve_gain(&self, sender_uuid: u128, category: Option<&str>) -> f32 {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .resolve_gain(sender_uuid, category)
    }

    pub fn update<R>(&self, f: impl FnOnce(&mut VoiceSettings) -> R) -> R {
        let mut settings = self.settings.write().unwrap_or_else(|e| e.into_inner());
        let res = f(&mut settings);
        settings.sync_controls(&self.controls);
        res
    }

    pub fn reset_to_defaults(&self) {
        self.update(|s| *s = VoiceSettings::default());
    }
}

/// Horizon settings store backing `horizon-voicechat.txt`.
pub struct VoiceSettingsStore {
    pub(crate) config: Arc<VoiceConfigHandle>,
}

impl Store for VoiceSettingsStore {
    fn file(&self) -> &'static str {
        SETTINGS_FILE
    }

    fn owns(&self, key: &str) -> bool {
        key.starts_with(KEY_PREFIX)
    }

    fn defaults(&self) {
        self.config.reset_to_defaults();
    }

    fn load(&self, key: &str, value: &str) {
        self.config.update(|s| s.load_line(key, value));
    }

    fn save(&self, line: &mut dyn FnMut(&str, &str)) {
        self.config.snapshot().save_lines(line);
    }

    fn is_default(&self) -> bool {
        self.config.snapshot() == VoiceSettings::default()
    }
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 4.0)
    } else {
        1.0
    }
}

fn sanitize_value(value: &str) -> String {
    value.replace(['\r', '\n'], "").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrips_settings_and_per_player_volumes() {
        let config = Arc::new(VoiceConfigHandle::new());
        let store = VoiceSettingsStore {
            config: Arc::clone(&config),
        };
        assert!(store.is_default());

        let alice = 0x1111_2222_3333_4444_5555_6666_7777_8888;
        let bob = 0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111;
        config.update(|s| {
            s.master_volume = 1.5;
            s.mic_gain = 1.25;
            s.denoise = false;
            s.mode = VoiceMode::PushToTalk;
            s.vad_threshold_db = -32.5;
            s.muted = true;
            s.input_device = Some("USB Condenser Mic".into());
            s.set_player_volume(alice, 0.0);
            s.set_player_volume(bob, 2.0);
            s.set_category_volume("music", 0.5);
            s.remember_player(alice, "Alice");
        });
        assert!(!store.is_default());

        let mut lines = Vec::new();
        store.save(&mut |k, v| lines.push((k.to_owned(), v.to_owned())));

        store.defaults();
        assert!(store.is_default());
        for (k, v) in &lines {
            assert!(store.owns(k), "expected store to own {k}");
            store.load(k, v);
        }

        let loaded = config.snapshot();
        assert!((loaded.master_volume - 1.5).abs() < 1e-3);
        assert!((loaded.mic_gain - 1.25).abs() < 1e-3);
        assert!(!loaded.denoise);
        assert_eq!(loaded.mode, VoiceMode::PushToTalk);
        assert!((loaded.vad_threshold_db - (-32.5)).abs() < 0.2);
        assert!(loaded.muted);
        assert_eq!(loaded.input_device.as_deref(), Some("USB Condenser Mic"));
        assert_eq!(loaded.player_volume(alice), 0.0);
        assert!((loaded.player_volume(bob) - 2.0).abs() < 1e-3);
        assert_eq!(
            loaded.known_players.get(&alice).map(String::as_str),
            Some("Alice")
        );
    }

    #[test]
    fn resolve_gain_follows_player_then_category_then_other() {
        let mut s = VoiceSettings {
            master_volume: 1.5,
            ..VoiceSettings::default()
        };
        let player_id = 42;
        s.remember_player(player_id, "Alice");
        s.set_player_volume(player_id, 0.5);
        s.set_category_volume("npc", 0.25);
        s.set_category_volume("other", 0.5);

        // Known player overrides any category.
        assert!((s.resolve_gain(player_id, Some("npc")) - 0.75).abs() < 1e-5);
        // Non-player category source uses category volume.
        assert!((s.resolve_gain(999, Some("npc")) - 0.375).abs() < 1e-5);
        // Non-player without category falls back to "other".
        assert!((s.resolve_gain(999, None) - 0.75).abs() < 1e-5);
    }
}
