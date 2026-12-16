//! In-game UI pages registered with `horizon_hooks::pages`.

use std::{collections::HashSet, sync::Mutex};

use horizon_hooks::pages::{self, Act, Label, Page, Place, Row};

use crate::{
    audio::{capture::list_input_devices, dsp::VoiceMode},
    net::VoiceStatus,
    protocol::GroupType,
};

pub const PAGE_SETTINGS_ID: &str = "horizon-voicechat.settings";
pub const PAGE_GROUPS_ID: &str = "horizon-voicechat.groups";
pub const PAGE_VOLUMES_ID: &str = "horizon-voicechat.volumes";

pub static SETTINGS_PAGE: VoiceSettingsPage = VoiceSettingsPage;
pub static GROUPS_PAGE: VoiceGroupsPage = VoiceGroupsPage::new();
pub static VOLUMES_PAGE: PlayerVolumesPage = PlayerVolumesPage::new();

const PRESET_GROUP_NAMES: [&str; 6] = [
    "Squad",
    "Team Alpha",
    "Team Bravo",
    "Lobby",
    "Chill",
    "Party",
];

pub fn register() {
    for page in [
        &SETTINGS_PAGE as &'static dyn Page,
        &GROUPS_PAGE as &'static dyn Page,
        &VOLUMES_PAGE as &'static dyn Page,
    ] {
        if let Err(err) = pages::register(page) {
            log::warn!("Failed to register voice chat page {}: {err}", page.id());
        }
    }
}

pub struct VoiceSettingsPage;

impl VoiceSettingsPage {
    fn device_choices() -> Vec<Option<String>> {
        let mut out = vec![None];
        for name in list_input_devices() {
            out.push(Some(name));
        }
        out
    }
}

impl Page for VoiceSettingsPage {
    fn id(&self) -> &'static str {
        PAGE_SETTINGS_ID
    }

    fn title(&self) -> &'static str {
        "voicechat.page.settings"
    }

    fn place(&self) -> Place {
        Place::Pause
    }

    fn rows(&self, rows: &mut Vec<Row>) {
        let backend = crate::backend();
        let s = backend.config().snapshot();
        let controls = backend.controls();
        let db = controls.last_db();
        let tx = if controls
            .transmitting
            .load(std::sync::atomic::Ordering::Acquire)
        {
            " [TX]"
        } else {
            ""
        };
        let status_line = match backend.status() {
            VoiceStatus::Disconnected => "Not in multiplayer server".to_owned(),
            VoiceStatus::AwaitingSecret => "Waiting for server secret...".to_owned(),
            VoiceStatus::Error => "UDP error / timed out".to_owned(),
            VoiceStatus::Udp(phase) => format!("UDP: {phase:?} | Mic: {db:.1} dB{tx}"),
        };

        rows.push(Row::Heading("voicechat.heading.status")); // 0
        rows.push(Row::Note(status_line)); // 1
        rows.push(Row::Heading("voicechat.heading.navigation")); // 2
        rows.push(Row::button("voicechat.opt.open_groups").half()); // 3
        rows.push(Row::button("voicechat.opt.open_volumes").half()); // 4
        rows.push(Row::Heading("voicechat.heading.audio")); // 5
        rows.push(Row::Slider {
            label: "voicechat.opt.master_volume",
            value: (s.master_volume / 2.0).clamp(0.0, 1.0),
            text: Label::Value(format!("{}%", (s.master_volume * 100.0).round() as i32)),
        }); // 6
        rows.push(Row::Slider {
            label: "voicechat.opt.mic_gain",
            value: (s.mic_gain / 4.0).clamp(0.0, 1.0),
            text: Label::Value(format!("{}%", (s.mic_gain * 100.0).round() as i32)),
        }); // 7
        rows.push(Row::Cycle {
            label: "voicechat.opt.mode",
            value: Label::Key(match s.mode {
                VoiceMode::VoiceActivation => "voicechat.mode.vad",
                VoiceMode::PushToTalk => "voicechat.mode.ptt",
            }),
        }); // 8
        rows.push(Row::Slider {
            label: "voicechat.opt.vad_threshold",
            value: ((s.vad_threshold_db + 100.0) / 90.0).clamp(0.0, 1.0),
            text: Label::Value(format!("{:.0} dB", s.vad_threshold_db)),
        }); // 9
        rows.push(Row::Toggle {
            label: "voicechat.opt.denoise",
            on: s.denoise,
        }); // 10
        rows.push(Row::Cycle {
            label: "voicechat.opt.input_device",
            value: match &s.input_device {
                Some(name) => Label::Value(name.clone()),
                None => Label::Key("voicechat.device.default"),
            },
        }); // 11
        rows.push(Row::Toggle {
            label: "voicechat.opt.muted",
            on: s.muted,
        }); // 12
        rows.push(Row::Toggle {
            label: "voicechat.opt.disabled",
            on: s.disabled,
        }); // 13
    }

    fn act(&self, row: usize, act: Act) {
        let backend = crate::backend();
        let cfg = backend.config();
        let back = matches!(act, Act::PressBack);
        match (row, act) {
            (3, Act::Press) => pages::open(PAGE_GROUPS_ID),
            (4, Act::Press) => pages::open(PAGE_VOLUMES_ID),
            (6, Act::Slide(v)) => {
                let vol = ((v.clamp(0.0, 1.0) * 200.0).round() / 100.0).clamp(0.0, 2.0);
                cfg.update(|s| s.master_volume = vol);
            }
            (7, Act::Slide(v)) => {
                let gain = ((v.clamp(0.0, 1.0) * 400.0).round() / 100.0).clamp(0.0, 4.0);
                cfg.update(|s| s.mic_gain = gain);
            }
            (8, Act::Press | Act::PressBack) => {
                cfg.update(|s| {
                    s.mode = match s.mode {
                        VoiceMode::VoiceActivation => VoiceMode::PushToTalk,
                        VoiceMode::PushToTalk => VoiceMode::VoiceActivation,
                    };
                });
            }
            (9, Act::Slide(v)) => {
                let db = (-100.0 + v.clamp(0.0, 1.0) * 90.0)
                    .round()
                    .clamp(-100.0, -10.0);
                cfg.update(|s| s.vad_threshold_db = db);
            }
            (10, Act::Press | Act::PressBack) => {
                cfg.update(|s| s.denoise = !s.denoise);
            }
            (11, Act::Press | Act::PressBack) => {
                let choices = Self::device_choices();
                cfg.update(|s| {
                    let cur = choices
                        .iter()
                        .position(|c| *c == s.input_device)
                        .unwrap_or(0);
                    let next = if back {
                        (cur + choices.len() - 1) % choices.len()
                    } else {
                        (cur + 1) % choices.len()
                    };
                    s.input_device = choices[next].clone();
                });
            }
            (12, Act::Press | Act::PressBack) => {
                backend.toggle_muted();
            }
            (13, Act::Press | Act::PressBack) => {
                backend.toggle_disabled();
            }
            _ => {}
        }
    }
}

struct GroupsUiState {
    selected_idx: usize,
    preset_idx: usize,
    group_type: GroupType,
    hint_msg: Option<String>,
}

impl Default for GroupsUiState {
    fn default() -> Self {
        Self {
            selected_idx: 0,
            preset_idx: 0,
            group_type: GroupType::Normal,
            hint_msg: None,
        }
    }
}

pub struct VoiceGroupsPage {
    ui: Mutex<GroupsUiState>,
}

impl VoiceGroupsPage {
    pub const fn new() -> Self {
        Self {
            ui: Mutex::new(GroupsUiState {
                selected_idx: 0,
                preset_idx: 0,
                group_type: GroupType::Normal,
                hint_msg: None,
            }),
        }
    }
}

impl Default for VoiceGroupsPage {
    fn default() -> Self {
        Self::new()
    }
}

impl Page for VoiceGroupsPage {
    fn id(&self) -> &'static str {
        PAGE_GROUPS_ID
    }

    fn title(&self) -> &'static str {
        "voicechat.page.groups"
    }

    fn place(&self) -> Place {
        Place::HorizonSettings
    }

    fn rows(&self, rows: &mut Vec<Row>) {
        let backend = crate::backend();
        let groups: Vec<_> = backend.groups().into_iter().filter(|g| !g.hidden).collect();
        let own = backend.own_group();
        let states = backend.player_states();

        let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        if !groups.is_empty() && ui.selected_idx >= groups.len() {
            ui.selected_idx = 0;
        }

        let current_summary = match &own {
            Some(g) => {
                let members: Vec<&str> = states
                    .iter()
                    .filter(|p| p.group == Some(g.id))
                    .map(|p| p.name.as_str())
                    .collect();
                if members.is_empty() {
                    format!("{} ({:?})", g.name, g.group_type)
                } else {
                    format!("{} ({:?}) - {}", g.name, g.group_type, members.join(", "))
                }
            }
            None => "Not in any group".to_owned(),
        };

        rows.push(Row::Heading("voicechat.heading.current_group")); // 0
        rows.push(Row::Note(current_summary)); // 1
        rows.push(Row::button("voicechat.opt.leave_group").active(own.is_some())); // 2

        rows.push(Row::Heading("voicechat.heading.join_group")); // 3
        let selected_label = if let Some(g) = groups.get(ui.selected_idx) {
            let lock = if g.has_password { " [Password]" } else { "" };
            Label::Value(format!("{} ({:?}){lock}", g.name, g.group_type))
        } else {
            Label::Key("voicechat.group.none_available")
        };
        rows.push(Row::Cycle {
            label: "voicechat.opt.selected_group",
            value: selected_label,
        }); // 4
        rows.push(
            Row::button("voicechat.opt.join_group")
                .active(backend.groups_enabled() && !groups.is_empty()),
        ); // 5

        rows.push(Row::Heading("voicechat.heading.create_group")); // 6
        rows.push(Row::Cycle {
            label: "voicechat.opt.preset_name",
            value: Label::Value(PRESET_GROUP_NAMES[ui.preset_idx].to_owned()),
        }); // 7
        rows.push(Row::Cycle {
            label: "voicechat.opt.group_type",
            value: Label::Key(match ui.group_type {
                GroupType::Normal => "voicechat.group_type.normal",
                GroupType::Open => "voicechat.group_type.open",
                GroupType::Isolated => "voicechat.group_type.isolated",
            }),
        }); // 8
        rows.push(Row::button("voicechat.opt.create_group").active(backend.groups_enabled())); // 9

        let notice = backend
            .last_group_error()
            .or_else(|| ui.hint_msg.clone())
            .unwrap_or_else(|| "Custom name/pw: /voice group create <name> [pw]".to_owned());
        rows.push(Row::Note(notice)); // 10
        rows.push(Row::button("voicechat.opt.back_settings")); // 11
    }

    fn act(&self, row: usize, act: Act) {
        let backend = crate::backend();
        let groups: Vec<_> = backend.groups().into_iter().filter(|g| !g.hidden).collect();
        let back = matches!(act, Act::PressBack);
        match (row, act) {
            (2, Act::Press) => {
                backend.leave_group();
                self.ui.lock().unwrap_or_else(|e| e.into_inner()).hint_msg = None;
            }
            (4, Act::Press | Act::PressBack) if !groups.is_empty() => {
                let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.selected_idx = if back {
                    (ui.selected_idx + groups.len() - 1) % groups.len()
                } else {
                    (ui.selected_idx + 1) % groups.len()
                };
            }
            (5, Act::Press) => {
                let idx = self
                    .ui
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .selected_idx;
                if let Some(group) = groups.get(idx) {
                    if group.has_password {
                        self.ui.lock().unwrap_or_else(|e| e.into_inner()).hint_msg = Some(format!(
                            "Password required: /voice group join \"{}\" <pw>",
                            group.name
                        ));
                    } else if let Err(err) = backend.join_group(group.id, None) {
                        self.ui.lock().unwrap_or_else(|e| e.into_inner()).hint_msg =
                            Some(err.to_string());
                    }
                }
            }
            (7, Act::Press | Act::PressBack) => {
                let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.preset_idx = if back {
                    (ui.preset_idx + PRESET_GROUP_NAMES.len() - 1) % PRESET_GROUP_NAMES.len()
                } else {
                    (ui.preset_idx + 1) % PRESET_GROUP_NAMES.len()
                };
            }
            (8, Act::Press | Act::PressBack) => {
                let mut ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
                ui.group_type = match (ui.group_type, back) {
                    (GroupType::Normal, false) | (GroupType::Isolated, true) => GroupType::Open,
                    (GroupType::Open, false) | (GroupType::Normal, true) => GroupType::Isolated,
                    (GroupType::Isolated, false) | (GroupType::Open, true) => GroupType::Normal,
                };
            }
            (9, Act::Press) => {
                let (name, gt) = {
                    let ui = self.ui.lock().unwrap_or_else(|e| e.into_inner());
                    (PRESET_GROUP_NAMES[ui.preset_idx], ui.group_type)
                };
                if let Err(err) = backend.create_group(name, None, gt) {
                    self.ui.lock().unwrap_or_else(|e| e.into_inner()).hint_msg =
                        Some(err.to_string());
                }
            }
            (11, Act::Press) => pages::open(PAGE_SETTINGS_ID),
            _ => {}
        }
    }
}

#[derive(Clone)]
enum VolumeTarget {
    Player(u128),
    Category(String),
}

pub struct PlayerVolumesPage {
    targets: Mutex<Vec<(usize, VolumeTarget)>>,
}

impl PlayerVolumesPage {
    pub const fn new() -> Self {
        Self {
            targets: Mutex::new(Vec::new()),
        }
    }
}

impl Default for PlayerVolumesPage {
    fn default() -> Self {
        Self::new()
    }
}

impl Page for PlayerVolumesPage {
    fn id(&self) -> &'static str {
        PAGE_VOLUMES_ID
    }

    fn title(&self) -> &'static str {
        "voicechat.page.volumes"
    }

    fn place(&self) -> Place {
        Place::HorizonSettings
    }

    fn rows(&self, rows: &mut Vec<Row>) {
        let backend = crate::backend();
        let cfg = backend.config().snapshot();
        let own = backend.own_uuid();

        let mut players: Vec<(u128, String, bool)> = Vec::new();
        let mut seen = HashSet::new();
        for ps in backend.player_states() {
            if Some(ps.uuid) == own {
                continue;
            }
            seen.insert(ps.uuid);
            players.push((ps.uuid, ps.name, !ps.disconnected));
        }
        for (uuid, name) in &cfg.known_players {
            if Some(*uuid) == own || seen.contains(uuid) {
                continue;
            }
            players.push((*uuid, name.clone(), false));
        }
        players.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });

        let categories = backend.categories();

        let mut mapping = Vec::new();
        rows.push(Row::Heading("voicechat.heading.players"));
        if players.is_empty() {
            rows.push(Row::Note("No other players recorded yet".to_owned()));
        } else {
            for (uuid, name, online) in players {
                let vol = cfg.player_volume(uuid);
                let tag = if online { "" } else { " (offline)" };
                let row_idx = rows.len();
                rows.push(Row::Slider {
                    label: "voicechat.opt.player_volume",
                    value: (vol / 2.0).clamp(0.0, 1.0),
                    text: Label::Value(format!("{name}{tag}: {}%", (vol * 100.0).round() as i32)),
                });
                mapping.push((row_idx, VolumeTarget::Player(uuid)));
            }
        }

        if !categories.is_empty() {
            rows.push(Row::Heading("voicechat.heading.categories"));
            for cat in categories {
                let vol = cfg.category_volumes.get(&cat.id).copied().unwrap_or(1.0);
                let row_idx = rows.len();
                rows.push(Row::Slider {
                    label: "voicechat.opt.category_volume",
                    value: (vol / 2.0).clamp(0.0, 1.0),
                    text: Label::Value(format!("{}: {}%", cat.name, (vol * 100.0).round() as i32)),
                });
                mapping.push((row_idx, VolumeTarget::Category(cat.id)));
            }
        }

        rows.push(Row::button("voicechat.opt.back_settings"));
        *self.targets.lock().unwrap_or_else(|e| e.into_inner()) = mapping;
    }

    fn act(&self, row: usize, act: Act) {
        let backend = crate::backend();
        match act {
            Act::Slide(v) => {
                let target = self
                    .targets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|(idx, _)| *idx == row)
                    .map(|(_, t)| t.clone());
                let Some(target) = target else {
                    return;
                };
                let vol = ((v.clamp(0.0, 1.0) * 200.0).round() / 100.0).clamp(0.0, 2.0);
                match target {
                    VolumeTarget::Player(uuid) => {
                        backend.config().update(|s| s.set_player_volume(uuid, vol));
                    }
                    VolumeTarget::Category(cat) => {
                        backend
                            .config()
                            .update(|s| s.set_category_volume(&cat, vol));
                    }
                }
            }
            Act::Press => {
                // Back button sits right after the last target row.
                let is_back = self
                    .targets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .all(|(idx, _)| *idx != row);
                if is_back {
                    pages::open(PAGE_SETTINGS_ID);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PlayerState;
    use horizon_hooks::voice::{Backend, ServerJoin};

    #[test]
    fn settings_page_updates_voice_config_cleanly() {
        let page = VoiceSettingsPage;
        let mut rows = Vec::new();
        page.rows(&mut rows);
        assert!(rows.len() >= 14);

        page.act(6, Act::Slide(0.75)); // 150% master volume
        page.act(8, Act::Press); // switch VAD -> PTT
        page.act(10, Act::Press); // toggle denoise
        let snap = crate::backend().config().snapshot();
        assert!((snap.master_volume - 1.5).abs() < 1e-3);
        assert_eq!(snap.mode, VoiceMode::PushToTalk);
        assert!(!snap.denoise);
    }

    #[test]
    fn player_volumes_page_maps_dynamic_slider_rows_to_player_uuids() {
        let backend = crate::backend();
        backend.on_play_login(&ServerJoin {
            peer_ip: Some("127.0.0.1".into()),
            address: "127.0.0.1:25565".into(),
            player_uuid: 1,
        });
        let p = PlayerState {
            disabled: false,
            disconnected: false,
            uuid: 999,
            name: "Zoe".into(),
            group: None,
        };
        backend.on_custom_payload(
            crate::protocol::channels::CHANNEL_PLAYER_STATE,
            &p.encode().unwrap(),
        );

        let page = PlayerVolumesPage::new();
        let mut rows = Vec::new();
        page.rows(&mut rows);
        let zoe_row = rows
            .iter()
            .position(
                |r| matches!(r, Row::Slider { text: Label::Value(t), .. } if t.starts_with("Zoe")),
            )
            .unwrap();
        page.act(zoe_row, Act::Slide(0.25)); // 50%
        assert!((backend.config().snapshot().player_volume(999) - 0.5).abs() < 1e-3);

        backend.on_disconnect();
    }
}
