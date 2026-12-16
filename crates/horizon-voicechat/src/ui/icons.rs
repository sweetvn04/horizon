//! Name tag and Tab list 8×8 status icons drawn via `horizon_hooks::Hooks`.

use horizon_hooks::{
    Hooks,
    players::{Mark, NameDecoration, PlayerModel, Sprites},
};

use crate::net::VoiceStatus;

/// Bright green speaker + sound waves (8×8, `0xAARRGGBB`).
pub static ICON_SPEAKING: Mark = &[
    (1, 3, 1, 2, 0xFF4ADE80),
    (2, 2, 1, 4, 0xFF4ADE80),
    (3, 1, 1, 6, 0xFF22C55E),
    (5, 2, 1, 4, 0xFFA7F3D0),
    (6, 1, 1, 1, 0xFF4ADE80),
    (7, 2, 1, 4, 0xFF4ADE80),
    (6, 6, 1, 1, 0xFF4ADE80),
];

/// Aqua/blue smaller speaker wave for whispering players.
pub static ICON_WHISPERING: Mark = &[
    (1, 3, 1, 2, 0xFF38BDF8),
    (2, 2, 1, 4, 0xFF38BDF8),
    (3, 1, 1, 6, 0xFF0EA5E9),
    (5, 3, 1, 2, 0xFFBAE6FD),
    (6, 2, 1, 1, 0xFF7DD3FC),
    (6, 5, 1, 1, 0xFF7DD3FC),
];

/// Muted / disabled speaker with red diagonal slash.
pub static ICON_DISABLED: Mark = &[
    (1, 3, 1, 2, 0xFF9CA3AF),
    (2, 2, 1, 4, 0xFF9CA3AF),
    (3, 1, 1, 6, 0xFF6B7280),
    (1, 1, 1, 1, 0xFFEF4444),
    (2, 2, 1, 1, 0xFFEF4444),
    (3, 3, 1, 1, 0xFFEF4444),
    (4, 4, 1, 1, 0xFFEF4444),
    (5, 5, 1, 1, 0xFFEF4444),
    (6, 6, 1, 1, 0xFFEF4444),
];

/// Disconnected/no-voice-mod grey plug icon.
pub static ICON_DISCONNECTED: Mark = &[
    (2, 2, 1, 2, 0xFF9CA3AF),
    (5, 2, 1, 2, 0xFF9CA3AF),
    (1, 4, 6, 2, 0xFF6B7280),
    (3, 6, 2, 1, 0xFF4B5563),
];

/// Resolves which 8×8 icon (if any) belongs next to `uuid`'s name or Tab row on the global backend.
pub fn icon_for_player(uuid: u128) -> Option<Mark> {
    icon_for_player_in(crate::backend(), uuid)
}

/// Resolves which 8×8 icon (if any) belongs next to `uuid`'s name or Tab row on `backend`.
pub fn icon_for_player_in(backend: &crate::net::VoiceBackend, uuid: u128) -> Option<Mark> {
    if backend.status() == VoiceStatus::Disconnected {
        return None;
    }

    if backend.own_uuid() == Some(uuid) {
        if backend.config().snapshot().disabled {
            return Some(ICON_DISABLED);
        }
        if backend.is_talking(uuid) {
            return Some(if backend.is_whispering(uuid) {
                ICON_WHISPERING
            } else {
                ICON_SPEAKING
            });
        }
        return None;
    }

    if let Some(ps) = backend.player_state(uuid) {
        if ps.disconnected {
            return Some(ICON_DISCONNECTED);
        }
        if ps.disabled {
            return Some(ICON_DISABLED);
        }
    }

    if backend.is_talking(uuid) {
        return Some(if backend.is_whispering(uuid) {
            ICON_WHISPERING
        } else {
            ICON_SPEAKING
        });
    }

    None
}

pub struct VoiceHooks;

pub static VOICE_HOOKS: VoiceHooks = VoiceHooks;

impl Hooks for VoiceHooks {
    fn name_decoration(
        &self,
        model: &PlayerModel,
        _sprites: &dyn Sprites,
    ) -> Option<NameDecoration> {
        let uuid = model.uuid?;
        let mark = icon_for_player(uuid)?;
        Some(NameDecoration::new(Some(mark), None, None))
    }

    fn player_mark(&self, uuid: u128) -> Option<Mark> {
        icon_for_player(uuid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_rects_fit_inside_8x8_mark_bounds() {
        for mark in [
            ICON_SPEAKING,
            ICON_WHISPERING,
            ICON_DISABLED,
            ICON_DISCONNECTED,
        ] {
            for &(x, y, w, h, _) in mark {
                assert!(x + w <= 8 && y + h <= 8, "rect out of 8x8: {x},{y} {w}x{h}");
            }
        }
    }
}
