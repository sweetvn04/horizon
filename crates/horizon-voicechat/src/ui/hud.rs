//! HUD overlays: bottom-left mic/status badge and top-left group members & active speakers.

use horizon_hooks::hud::{Canvas, Corner, Layer};

use super::icons::{
    ICON_DISABLED, ICON_DISCONNECTED, ICON_SPEAKING, ICON_WHISPERING, icon_for_player_in,
};
use crate::net::{ConnectionPhase, VoiceBackend, VoiceStatus};

pub struct VoiceHud;

pub static VOICE_HUD: VoiceHud = VoiceHud;

const ICON_SIZE: f32 = 10.0;
const PAD_X: f32 = 5.0;
const PAD_Y: f32 = 4.0;
const GAP: f32 = 5.0;
const BOX_H: f32 = 18.0;
const ROW_H: f32 = 13.0;
const MAX_TOP_LEFT_ROWS: usize = 12;

impl Layer for VoiceHud {
    fn draw(&self, canvas: &mut dyn Canvas) {
        let backend = crate::backend();
        let status = backend.status();
        if status == VoiceStatus::Disconnected {
            return;
        }
        draw_mic_badge(canvas, backend, status);
        if status == VoiceStatus::Udp(ConnectionPhase::Connected) {
            draw_group_and_speakers(canvas, backend);
        }
    }
}

fn draw_mic_badge(canvas: &mut dyn Canvas, backend: &VoiceBackend, status: VoiceStatus) {
    let settings = backend.config().snapshot();
    let controls = backend.controls();
    let transmitting = controls
        .transmitting
        .load(std::sync::atomic::Ordering::Acquire);
    let whispering = controls
        .whispering
        .load(std::sync::atomic::Ordering::Acquire);

    let (label, icon_kind, color, bg) = match status {
        VoiceStatus::Disconnected => return,
        VoiceStatus::AwaitingSecret
        | VoiceStatus::Udp(
            ConnectionPhase::Connecting
            | ConnectionPhase::Authenticating
            | ConnectionPhase::CheckingConnection,
        ) => (
            canvas.tr("voicechat.hud.connecting"),
            IconKind::Plug,
            0xFFFBBF24,
            0x9911161D,
        ),
        VoiceStatus::Error
        | VoiceStatus::Udp(ConnectionPhase::TimedOut | ConnectionPhase::Stopped) => (
            canvas.tr("voicechat.hud.disconnected"),
            IconKind::Plug,
            0xFFF87171,
            0x99261215,
        ),
        VoiceStatus::Udp(ConnectionPhase::Connected) => {
            if settings.disabled {
                (
                    canvas.tr("voicechat.hud.disabled"),
                    IconKind::Disabled,
                    0xFFEF4444,
                    0x99261215,
                )
            } else if settings.muted {
                (
                    canvas.tr("voicechat.hud.muted"),
                    IconKind::Muted,
                    0xFFEF4444,
                    0x99261215,
                )
            } else if transmitting && whispering {
                (
                    canvas.tr("voicechat.hud.whisper"),
                    IconKind::MicActive,
                    0xFF38BDF8,
                    0xB80E2738,
                )
            } else if transmitting {
                (
                    canvas.tr("voicechat.hud.speaking"),
                    IconKind::MicActive,
                    0xFF4ADE80,
                    0xB80F2D1D,
                )
            } else {
                (String::new(), IconKind::MicIdle, 0xFFD1D5DB, 0x9911161D)
            }
        }
    };

    let group_label = backend.own_group().map(|g| format!("[{}]", g.name));
    let full_text = match (label.is_empty(), &group_label) {
        (true, Some(g)) => g.clone(),
        (false, Some(g)) => format!("{label}  {g}"),
        (false, None) => label,
        (true, None) => String::new(),
    };

    let text_w = if full_text.is_empty() {
        0.0
    } else {
        GAP + canvas.text_width(&full_text)
    };
    let box_w = PAD_X * 2.0 + ICON_SIZE + text_w;

    let Some((x, y)) = canvas.place(Corner::BottomLeft, box_w, BOX_H) else {
        return;
    };

    canvas.fill(x, y, box_w, BOX_H, bg);
    if transmitting && !settings.muted && !settings.disabled {
        // Bright left accent bar makes active transmission stand out immediately.
        canvas.fill(x, y, 2.0, BOX_H, color);
    }
    draw_icon(canvas, x + PAD_X, y + PAD_Y, icon_kind, color);
    if !full_text.is_empty() {
        canvas.text(
            x + PAD_X + ICON_SIZE + GAP,
            y + 5.0,
            &full_text,
            color,
            true,
        );
    }
}

#[derive(Clone, Copy)]
enum MemberBadge {
    Speaking,
    Whispering,
    Disabled,
    Disconnected,
    Idle,
}

struct TopLeftRow {
    name: String,
    badge: MemberBadge,
}

fn collect_top_left_rows(backend: &VoiceBackend) -> (Option<String>, Vec<TopLeftRow>) {
    let own_uuid = backend.own_uuid();
    let own_group = backend.own_group();
    let states = backend.player_states();
    let mut rows = Vec::new();

    if let Some(group) = &own_group {
        for ps in &states {
            if ps.group != Some(group.id) {
                continue;
            }
            let badge = badge_for(backend, own_uuid, ps.uuid, ps.disabled, ps.disconnected);
            rows.push(TopLeftRow {
                name: ps.name.clone(),
                badge,
            });
        }
        // Append any active non-group speakers talking nearby (proximity in Normal/Open groups).
        for ps in &states {
            if ps.group == Some(group.id) || Some(ps.uuid) == own_uuid {
                continue;
            }
            if backend.is_talking(ps.uuid) {
                let badge = if backend.is_whispering(ps.uuid) {
                    MemberBadge::Whispering
                } else {
                    MemberBadge::Speaking
                };
                rows.push(TopLeftRow {
                    name: format!("{}*", ps.name),
                    badge,
                });
            }
        }
    } else {
        for ps in &states {
            if Some(ps.uuid) == own_uuid || !backend.is_talking(ps.uuid) {
                continue;
            }
            let badge = if backend.is_whispering(ps.uuid) {
                MemberBadge::Whispering
            } else {
                MemberBadge::Speaking
            };
            rows.push(TopLeftRow {
                name: ps.name.clone(),
                badge,
            });
        }
    }

    rows.truncate(MAX_TOP_LEFT_ROWS);
    (own_group.map(|g| format!("[{}]", g.name)), rows)
}

fn badge_for(
    backend: &VoiceBackend,
    own_uuid: Option<u128>,
    uuid: u128,
    state_disabled: bool,
    state_disconnected: bool,
) -> MemberBadge {
    let mark = icon_for_player_in(backend, uuid);
    if mark == Some(ICON_WHISPERING) {
        return MemberBadge::Whispering;
    }
    if mark == Some(ICON_SPEAKING) {
        return MemberBadge::Speaking;
    }
    if mark == Some(ICON_DISCONNECTED) || state_disconnected {
        return MemberBadge::Disconnected;
    }
    let self_muted = own_uuid == Some(uuid) && backend.config().snapshot().muted;
    if mark == Some(ICON_DISABLED) || state_disabled || self_muted {
        return MemberBadge::Disabled;
    }
    MemberBadge::Idle
}

fn draw_group_and_speakers(canvas: &mut dyn Canvas, backend: &VoiceBackend) {
    let (header, rows) = collect_top_left_rows(backend);
    if header.is_none() && rows.is_empty() {
        return;
    }

    let mut max_w = header
        .as_deref()
        .map_or(0.0, |h| PAD_X * 2.0 + canvas.text_width(h));
    for r in &rows {
        let w = PAD_X * 2.0 + 10.0 + GAP + canvas.text_width(&r.name);
        if w > max_w {
            max_w = w;
        }
    }
    let header_h = if header.is_some() { ROW_H } else { 0.0 };
    let total_h = PAD_Y + header_h + rows.len() as f32 * ROW_H + PAD_Y;
    let Some((x, y)) = canvas.place(Corner::TopLeft, max_w, total_h) else {
        return;
    };

    canvas.fill(x, y, max_w, total_h, 0x9911161D);
    let mut cur_y = y + PAD_Y;
    if let Some(title) = header {
        canvas.text(x + PAD_X, cur_y + 1.0, &title, 0xFF93C5FD, true);
        cur_y += ROW_H;
    }

    for row in rows {
        let (text_color, row_bg, kind) = match row.badge {
            MemberBadge::Speaking => (0xFF4ADE80, Some(0x3322C55E), Some(IconKind::Speaker)),
            MemberBadge::Whispering => (0xFF38BDF8, Some(0x330EA5E9), Some(IconKind::Speaker)),
            MemberBadge::Disabled => (0xFFFCA5A5, None, Some(IconKind::Disabled)),
            MemberBadge::Disconnected => (0xFF9CA3AF, None, Some(IconKind::Plug)),
            MemberBadge::Idle => (0xFFD1D5DB, None, None),
        };
        if let Some(hl) = row_bg {
            canvas.fill(x + 1.0, cur_y - 1.0, max_w - 2.0, ROW_H - 1.0, hl);
        }
        if let Some(icon) = kind {
            draw_icon(canvas, x + PAD_X, cur_y, icon, text_color);
        } else {
            // Subtle idle dot for quiet group members.
            canvas.fill(x + PAD_X + 3.0, cur_y + 3.0, 3.0, 3.0, 0xFF6B7280);
        }
        canvas.text(
            x + PAD_X + 10.0 + GAP,
            cur_y + 1.0,
            &row.name,
            text_color,
            true,
        );
        cur_y += ROW_H;
    }
}

#[derive(Clone, Copy)]
enum IconKind {
    MicIdle,
    MicActive,
    Speaker,
    Muted,
    Disabled,
    Plug,
}

fn draw_icon(canvas: &mut dyn Canvas, x: f32, y: f32, kind: IconKind, color: u32) {
    match kind {
        IconKind::MicIdle | IconKind::MicActive | IconKind::Muted => {
            // Mic capsule + stand.
            canvas.fill(x + 2.0, y + 1.0, 4.0, 5.0, color);
            canvas.fill(x + 1.0, y + 5.0, 6.0, 1.0, color);
            canvas.fill(x + 3.0, y + 6.0, 2.0, 3.0, color);
            canvas.fill(x + 1.0, y + 8.0, 6.0, 1.0, color);
            if matches!(kind, IconKind::MicActive) {
                canvas.fill(x + 7.0, y + 2.0, 1.0, 3.0, color);
                canvas.fill(x + 9.0, y + 1.0, 1.0, 5.0, color);
            } else if matches!(kind, IconKind::Muted) {
                for i in 0..8 {
                    let f = i as f32;
                    canvas.fill(x + 1.0 + f, y + 1.0 + f, 1.5, 1.5, 0xFFFCA5A5);
                }
            }
        }
        IconKind::Speaker => {
            canvas.fill(x + 1.0, y + 3.0, 2.0, 3.0, color);
            canvas.fill(x + 3.0, y + 1.0, 2.0, 7.0, color);
            canvas.fill(x + 6.0, y + 2.0, 1.0, 5.0, color);
            canvas.fill(x + 8.0, y + 1.0, 1.0, 7.0, color);
        }
        IconKind::Disabled => {
            canvas.fill(x + 1.0, y + 3.0, 2.0, 4.0, color);
            canvas.fill(x + 3.0, y + 2.0, 2.0, 6.0, color);
            for i in 0..8 {
                let f = i as f32;
                canvas.fill(x + 1.0 + f, y + 1.0 + f, 1.5, 1.5, 0xFFFCA5A5);
            }
        }
        IconKind::Plug => {
            canvas.fill(x + 2.0, y + 2.0, 2.0, 3.0, color);
            canvas.fill(x + 6.0, y + 2.0, 2.0, 3.0, color);
            canvas.fill(x + 1.0, y + 5.0, 8.0, 2.0, color);
            canvas.fill(x + 4.0, y + 7.0, 2.0, 2.0, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        ClientGroup, GroupType, PlayerState, SecretPacket, VoiceCodec, VoiceSecret,
        channels::{CHANNEL_ADD_GROUP, CHANNEL_JOINED_GROUP, CHANNEL_PLAYER_STATE, CHANNEL_SECRET},
    };
    use horizon_hooks::voice::{Backend, ServerJoin};
    use horizon_protocol::buf::Writer;

    #[test]
    fn collect_top_left_rows_lists_group_members_and_outside_speakers() {
        let backend = VoiceBackend::new();
        backend.on_play_login(&ServerJoin {
            peer_ip: Some("127.0.0.1".into()),
            address: "127.0.0.1:25565".into(),
            player_uuid: 1,
        });
        let secret = SecretPacket {
            secret: VoiceSecret::generate(),
            server_port: 24454,
            player_uuid: 1,
            codec: VoiceCodec::Voip,
            mtu_size: 1024,
            voice_chat_distance: 48.0,
            keep_alive: 1000,
            groups_enabled: true,
            voice_host: String::new(),
            allow_recording: false,
        };
        backend.on_custom_payload(CHANNEL_SECRET, &secret.encode().unwrap());

        let grp = ClientGroup {
            id: 50,
            name: "Squad".into(),
            has_password: false,
            persistent: false,
            hidden: false,
            group_type: GroupType::Normal,
        };
        backend.on_custom_payload(CHANNEL_ADD_GROUP, &grp.encode().unwrap());
        let mut joined = Writer::new();
        joined.bool(true);
        joined.uuid(50);
        joined.bool(false);
        backend.on_custom_payload(CHANNEL_JOINED_GROUP, &joined.data);
        for ps in [
            PlayerState {
                disabled: false,
                disconnected: false,
                uuid: 1,
                name: "Me".into(),
                group: Some(50),
            },
            PlayerState {
                disabled: true,
                disconnected: false,
                uuid: 2,
                name: "Alice".into(),
                group: Some(50),
            },
            PlayerState {
                disabled: false,
                disconnected: false,
                uuid: 3,
                name: "Bob".into(),
                group: None,
            },
        ] {
            backend.on_custom_payload(CHANNEL_PLAYER_STATE, &ps.encode().unwrap());
        }

        let (header, rows) = collect_top_left_rows(&backend);
        assert_eq!(header.as_deref(), Some("[Squad]"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "Alice");
        assert!(matches!(rows[0].badge, MemberBadge::Disabled));
        assert_eq!(rows[1].name, "Me");
        assert!(matches!(rows[1].badge, MemberBadge::Idle));
        backend.on_disconnect();
    }
}
