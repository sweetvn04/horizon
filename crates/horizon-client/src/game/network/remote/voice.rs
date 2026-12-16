//! Routes decoded voice chat audio frames into Horizon's 3D audio mixer.

use super::*;
use horizon_hooks::voice::{VoiceAudioFrame, VoiceSpace};

const DEFAULT_PLAYER_EYE_HEIGHT: f64 = 1.62;

impl<'a> Game<'a> {
    /// Drains pending voice frames from `horizon-hooks` and submits them to `self.audio`.
    pub(in crate::game) fn poll_voice_audio(&mut self, listener: [f64; 3]) {
        let Some(remote) = self.remote.as_ref().filter(|r| r.external_server) else {
            return;
        };

        let mut frames = Vec::new();
        horizon_hooks::voice::engine::drain_audio(&mut frames);
        if frames.is_empty() {
            return;
        }

        let camera_uuid = remote
            .camera
            .and_then(|cam_id| {
                remote
                    .level_players
                    .get(&cam_id)
                    .copied()
                    .or_else(|| remote.entities.get(&cam_id).map(|t| t.uuid))
            })
            .unwrap_or(remote.profile);

        for frame in frames {
            let Some((at, range, gain)) =
                resolve_frame_spatial(self, remote, camera_uuid, listener, &frame)
            else {
                continue;
            };
            self.audio.push_voice_with(
                "horizon:voicechat",
                frame.channel_id,
                &frame.samples,
                frame.rate,
                at,
                range,
                gain,
            );
        }
    }
}

fn resolve_frame_spatial(
    game: &Game<'_>,
    remote: &Remote,
    camera_uuid: u128,
    listener: [f64; 3],
    frame: &VoiceAudioFrame,
) -> Option<(Option<[f64; 3]>, Option<f32>, f32)> {
    match frame.space {
        VoiceSpace::Centered => Some((None, None, frame.gain)),
        VoiceSpace::Location { position, distance } => {
            if !within_range(listener, position, distance) {
                return None;
            }
            Some((Some(position), Some(distance), frame.gain))
        }
        VoiceSpace::Player { distance } => {
            if frame.sender_uuid == camera_uuid {
                return Some((None, None, frame.gain));
            }
            let (pos, death_volume) = find_sender_eye_and_death(game, remote, frame.sender_uuid)?;
            if !within_range(listener, pos, distance) {
                return None;
            }
            Some((Some(pos), Some(distance), frame.gain * death_volume))
        }
    }
}

fn find_sender_eye_and_death(
    game: &Game<'_>,
    remote: &Remote,
    sender_uuid: u128,
) -> Option<([f64; 3], f32)> {
    if let Some(mob) = game
        .mobs
        .iter()
        .find(|m| remote.level_players.get(&(m.id as i32)) == Some(&sender_uuid))
    {
        let death_volume = ((20.0 - mob.death_time as f32) / 20.0).clamp(0.0, 1.0);
        let pos = [
            mob.position.x,
            mob.position.y + mob.eye_height(),
            mob.position.z,
        ];
        return Some((pos, death_volume));
    }

    remote
        .entities
        .values()
        .find(|t| t.uuid == sender_uuid)
        .map(|t| {
            let eye = if t.kind == "minecraft:player" {
                DEFAULT_PLAYER_EYE_HEIGHT
            } else {
                0.0
            };
            ([t.position[0], t.position[1] + eye, t.position[2]], 1.0)
        })
}

fn within_range(listener: [f64; 3], pos: [f64; 3], max_distance: f32) -> bool {
    let limit = f64::from(max_distance) + 1.0;
    let dx = pos[0] - listener[0];
    let dy = pos[1] - listener[1];
    let dz = pos[2] - listener[2];
    dx * dx + dy * dy + dz * dz <= limit * limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn within_range_matches_svc_distance_plus_one_margin() {
        let listener = [0.0, 64.0, 0.0];
        assert!(within_range(listener, [48.5, 64.0, 0.0], 48.0));
        assert!(!within_range(listener, [50.0, 64.0, 0.0], 48.0));
        assert!(!within_range(listener, [20.0, 64.0, 0.0], 16.0));
    }
}
