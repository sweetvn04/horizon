//! Voice chat key mapping registrations and press dispatch.

use horizon_hooks::{actions::Mappings, voice::KeyOutcome};

use super::pages::{PAGE_GROUPS_ID, PAGE_SETTINGS_ID, PAGE_VOLUMES_ID};

pub const KEY_VOICE_CHAT: &str = "key.horizon.voice_chat";
pub const KEY_VOICE_GROUPS: &str = "key.horizon.voice_groups";
pub const KEY_VOICE_VOLUMES: &str = "key.horizon.voice_volumes";
pub const KEY_MUTE: &str = "key.horizon.voice_mute";
pub const KEY_DISABLE: &str = "key.horizon.voice_disable";
pub const KEY_PTT: &str = "key.horizon.voice_ptt";
pub const KEY_WHISPER: &str = "key.horizon.voice_whisper";

pub static MAPPINGS: &Mappings = &[
    (KEY_VOICE_CHAT, "key.keyboard.v", "multiplayer"),
    (KEY_VOICE_GROUPS, "key.keyboard.g", "multiplayer"),
    (KEY_VOICE_VOLUMES, "key.keyboard.unknown", "multiplayer"),
    (KEY_MUTE, "key.keyboard.m", "multiplayer"),
    (KEY_DISABLE, "key.keyboard.n", "multiplayer"),
    (KEY_PTT, "key.keyboard.caps_lock", "multiplayer"),
    (KEY_WHISPER, "key.keyboard.unknown", "multiplayer"),
];

pub fn handle_key_action(action: &str) -> KeyOutcome {
    let backend = crate::backend();
    match action {
        KEY_VOICE_CHAT => KeyOutcome::OpenPage(PAGE_SETTINGS_ID),
        KEY_VOICE_GROUPS => KeyOutcome::OpenPage(PAGE_GROUPS_ID),
        KEY_VOICE_VOLUMES => KeyOutcome::OpenPage(PAGE_VOLUMES_ID),
        KEY_MUTE => {
            backend.toggle_muted();
            KeyOutcome::Handled
        }
        KEY_DISABLE => {
            backend.toggle_disabled();
            KeyOutcome::Handled
        }
        _ => KeyOutcome::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_key_actions_open_pages_and_toggle_states() {
        assert_eq!(
            handle_key_action(KEY_VOICE_CHAT),
            KeyOutcome::OpenPage(PAGE_SETTINGS_ID)
        );
        assert_eq!(
            handle_key_action(KEY_VOICE_GROUPS),
            KeyOutcome::OpenPage(PAGE_GROUPS_ID)
        );
        assert_eq!(
            handle_key_action(KEY_VOICE_VOLUMES),
            KeyOutcome::OpenPage(PAGE_VOLUMES_ID)
        );
        assert_eq!(handle_key_action("key.other.unknown"), KeyOutcome::Ignored);
        assert_eq!(handle_key_action(KEY_MUTE), KeyOutcome::Handled);
        assert_eq!(handle_key_action(KEY_DISABLE), KeyOutcome::Handled);
    }
}
