//! Client-side `/voice ...` command parser for passworded groups, volume, and quick toggles.

use crate::{net::VoiceBackend, protocol::GroupType};

/// Handles `/voice ...` commands when connected to a remote server.
///
/// Returns `Some(message)` when consumed locally, or `None` to let the server handle the command.
pub fn handle_command(backend: &VoiceBackend, raw_command: &str) -> Option<String> {
    let tokens = tokenize(raw_command.trim());
    let first = tokens.first()?.to_ascii_lowercase();
    if first != "voice" && first != "vc" {
        return None;
    }

    let args = &tokens[1..];
    if args.is_empty() || args[0].eq_ignore_ascii_case("help") {
        return Some(help_text().into());
    }

    match args[0].to_ascii_lowercase().as_str() {
        "mute" => {
            let muted = backend.toggle_muted();
            Some(if muted {
                "[Voice] Microphone muted.".into()
            } else {
                "[Voice] Microphone unmuted.".into()
            })
        }
        "disable" => {
            let disabled = backend.toggle_disabled();
            Some(if disabled {
                "[Voice] Voice chat disabled.".into()
            } else {
                "[Voice] Voice chat enabled.".into()
            })
        }
        "group" => Some(handle_group_subcommand(backend, &args[1..])),
        "volume" | "vol" => Some(handle_volume_subcommand(backend, &args[1..])),
        other => Some(format!(
            "[Voice] Unknown subcommand '{other}'. {USAGE_HINT}"
        )),
    }
}

const USAGE_HINT: &str = "Try: /voice help";

fn help_text() -> &'static str {
    "[Voice] Commands:\n\
     /voice mute | /voice disable\n\
     /voice group list | leave\n\
     /voice group create <name> [password] [normal|open|isolated]\n\
     /voice group join <name> [password]\n\
     /voice volume <player> <0-200>"
}

fn handle_group_subcommand(backend: &VoiceBackend, args: &[String]) -> String {
    if !backend.groups_enabled()
        && !matches!(args.first().map(String::as_str), Some("list" | "leave"))
    {
        return "[Voice] Voice groups are disabled or not ready on this server yet.".into();
    }
    match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("list") => {
            let groups = backend.groups();
            if groups.is_empty() {
                return "[Voice] No voice groups available.".into();
            }
            let own = backend.own_group().map(|g| g.id);
            let lines: Vec<String> = groups
                .iter()
                .filter(|g| !g.hidden)
                .map(|g| {
                    let lock = if g.has_password { " [PW]" } else { "" };
                    let active = if own == Some(g.id) { " *" } else { "" };
                    format!("{} ({:?}){lock}{active}", g.name, g.group_type)
                })
                .collect();
            format!("[Voice] Groups: {}", lines.join(", "))
        }
        Some("leave") => {
            backend.leave_group();
            "[Voice] Left voice group.".into()
        }
        Some("create") => {
            let Some(name) = args.get(1) else {
                return "[Voice] Usage: /voice group create <name> [password] [normal|open|isolated]".into();
            };
            let (password, group_type) = match (args.get(2), args.get(3)) {
                (None, _) => (None, GroupType::Normal),
                (Some(a), None) => match parse_group_type(a) {
                    Some(gt) => (None, gt),
                    None => (Some(a.as_str()), GroupType::Normal),
                },
                (Some(pw), Some(gt_str)) => match parse_group_type(gt_str) {
                    Some(gt) => (Some(pw.as_str()), gt),
                    None => {
                        return "[Voice] Invalid group type (use normal, open, or isolated)."
                            .into();
                    }
                },
            };
            match backend.create_group(name, password, group_type) {
                Ok(()) => format!("[Voice] Creating group '{name}' ({group_type:?})..."),
                Err(err) => format!("[Voice] Cannot create group: {err}"),
            }
        }
        Some("join") => {
            let Some(target) = args.get(1) else {
                return "[Voice] Usage: /voice group join <name> [password]".into();
            };
            let groups = backend.groups();
            let found = groups
                .iter()
                .find(|g| g.name.eq_ignore_ascii_case(target))
                .or_else(|| {
                    groups.iter().find(|g| {
                        g.name
                            .to_ascii_lowercase()
                            .starts_with(&target.to_ascii_lowercase())
                    })
                });
            let Some(group) = found else {
                return format!("[Voice] Group '{target}' not found.");
            };
            let password = args.get(2).map(String::as_str);
            match backend.join_group(group.id, password) {
                Ok(()) => format!("[Voice] Joining group '{}'...", group.name),
                Err(err) => format!("[Voice] Cannot join group: {err}"),
            }
        }
        _ => "[Voice] Usage: /voice group <list|create|join|leave>".into(),
    }
}

fn handle_volume_subcommand(backend: &VoiceBackend, args: &[String]) -> String {
    let (Some(name_query), Some(pct_str)) = (args.first(), args.get(1)) else {
        return "[Voice] Usage: /voice volume <player> <0-400>".into();
    };
    let Ok(pct) = pct_str.trim_end_matches('%').parse::<f32>() else {
        return format!("[Voice] Invalid percentage '{pct_str}'.");
    };
    if !pct.is_finite() {
        return "[Voice] Invalid volume number.".into();
    }
    let scale = (pct / 100.0).clamp(0.0, 4.0);
    let states = backend.player_states();
    let cfg = backend.config().snapshot();
    let target = states
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name_query))
        .map(|p| (p.uuid, p.name.clone()))
        .or_else(|| {
            cfg.known_players
                .iter()
                .find(|(_, n)| n.eq_ignore_ascii_case(name_query))
                .map(|(&u, n)| (u, n.clone()))
        });

    let Some((uuid, exact_name)) = target else {
        return format!("[Voice] Player '{name_query}' not found.");
    };
    backend
        .config()
        .update(|s| s.set_player_volume(uuid, scale));
    format!(
        "[Voice] Set {exact_name} volume to {}%.",
        (scale * 100.0).round() as i32
    )
}

fn parse_group_type(token: &str) -> Option<GroupType> {
    match token.to_ascii_lowercase().as_str() {
        "normal" => Some(GroupType::Normal),
        "open" => Some(GroupType::Open),
        "isolated" => Some(GroupType::Isolated),
        _ => None,
    }
}

fn tokenize(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';

    for ch in input.chars() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        ClientGroup, ClientboundVoicePacket, PlayerState, SecretPacket, VoiceCodec, VoiceSecret,
        channels::{
            CHANNEL_ADD_GROUP, CHANNEL_CREATE_GROUP, CHANNEL_PLAYER_STATE, CHANNEL_SECRET,
            CHANNEL_SET_GROUP,
        },
    };
    use horizon_hooks::voice::{Backend, ServerJoin};

    #[test]
    fn voice_commands_handle_groups_and_volumes_without_leaking_to_server() {
        let backend = VoiceBackend::new();
        assert!(handle_command(&backend, "gamemode creative").is_none());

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

        let alice_state = PlayerState {
            disabled: false,
            disconnected: false,
            uuid: 42,
            name: "Alice".into(),
            group: None,
        };
        backend.on_custom_payload(CHANNEL_PLAYER_STATE, &alice_state.encode().unwrap());

        let vol_reply = handle_command(&backend, "voice volume Alice 150").unwrap();
        assert!(vol_reply.contains("150%"));
        assert!((backend.config().snapshot().player_volume(42) - 1.5).abs() < 1e-4);

        let create_reply =
            handle_command(&backend, r#"voice group create "Team Alpha" pass123 open"#).unwrap();
        assert!(create_reply.contains("Team Alpha"));

        let grp = ClientGroup {
            id: 555,
            name: "Team Alpha".into(),
            has_password: true,
            persistent: false,
            hidden: false,
            group_type: GroupType::Open,
        };
        backend.on_custom_payload(CHANNEL_ADD_GROUP, &grp.encode().unwrap());
        let join_reply =
            handle_command(&backend, r#"voice group join "Team Alpha" pass123"#).unwrap();
        assert!(join_reply.contains("Joining"));

        let mut sent = Vec::new();
        backend.tick(&mut |p| sent.push(p));
        assert!(sent.iter().any(|p| p.channel == CHANNEL_CREATE_GROUP));
        assert!(sent.iter().any(|p| p.channel == CHANNEL_SET_GROUP));
        let _ = ClientboundVoicePacket::AddGroup(grp);
    }
}
