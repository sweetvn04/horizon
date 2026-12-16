//! Short-lived speaking & whispering state tracker mirroring SVC's `TalkCache.java`.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Duration after the last active audio frame during which a speaker still shows as talking.
pub const TALK_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy)]
struct TalkEntry {
    last_spoke: Instant,
    whispering: bool,
}

/// Tracks which players recently emitted non-empty audio and whether they were whispering.
#[derive(Debug, Default)]
pub struct TalkCache {
    players: HashMap<u128, TalkEntry>,
}

impl TalkCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_speaking(&mut self, uuid: u128, whispering: bool, now: Instant) {
        self.players.insert(
            uuid,
            TalkEntry {
                last_spoke: now,
                whispering,
            },
        );
    }

    pub fn clear_speaking(&mut self, uuid: u128) {
        self.players.remove(&uuid);
    }

    pub fn clear_all(&mut self) {
        self.players.clear();
    }

    pub fn is_talking(&self, uuid: u128, now: Instant) -> bool {
        self.players
            .get(&uuid)
            .is_some_and(|e| now.saturating_duration_since(e.last_spoke) < TALK_TIMEOUT)
    }

    pub fn is_whispering(&self, uuid: u128, now: Instant) -> bool {
        self.players.get(&uuid).is_some_and(|e| {
            e.whispering && now.saturating_duration_since(e.last_spoke) < TALK_TIMEOUT
        })
    }

    /// Removes entries expired well past [`TALK_TIMEOUT`].
    pub fn prune(&mut self, now: Instant) {
        self.players
            .retain(|_, e| now.saturating_duration_since(e.last_spoke) < Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talk_cache_tracks_whispering_and_expires_after_timeout() {
        let mut cache = TalkCache::new();
        let t0 = Instant::now();
        cache.record_speaking(10, true, t0);

        assert!(cache.is_talking(10, t0 + Duration::from_millis(100)));
        assert!(cache.is_whispering(10, t0 + Duration::from_millis(100)));
        assert!(!cache.is_talking(10, t0 + TALK_TIMEOUT));
        assert!(!cache.is_whispering(10, t0 + TALK_TIMEOUT));

        cache.record_speaking(20, false, t0);
        assert!(cache.is_talking(20, t0));
        cache.clear_speaking(20);
        assert!(!cache.is_talking(20, t0));
    }
}
