//! Sequence-ordered jitter buffer for incoming voice packets.

use std::collections::BTreeMap;

/// Outcome of polling the jitter buffer for the next 20 ms playout slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopOutcome<T> {
    /// Next in-order packet is ready for decoding.
    Ready(T),
    /// A packet at the current sequence is missing while newer packets are queued (run PLC).
    Missing,
    /// Talkspurt ended or buffer is still filling its initial playout delay.
    Empty,
}

/// Reorders out-of-order packets, drops duplicates, and signals gaps for Opus PLC.
#[derive(Debug)]
pub struct JitterBuffer<T> {
    target_delay_frames: usize,
    max_window_frames: u64,
    started: bool,
    buffering_done: bool,
    next_seq: u64,
    queue: BTreeMap<u64, T>,
}

impl<T> JitterBuffer<T> {
    /// Creates a jitter buffer that prebuffers `target_delay_frames` before starting
    /// playout and drops packets further ahead than `max_window_frames`.
    pub fn new(target_delay_frames: usize, max_window_frames: u64) -> Self {
        Self {
            target_delay_frames: target_delay_frames.max(1),
            max_window_frames: max_window_frames.max(1),
            started: false,
            buffering_done: false,
            next_seq: 0,
            queue: BTreeMap::new(),
        }
    }

    /// Inserts packet with sequence number `seq`.
    pub fn push(&mut self, seq: u64, item: T) {
        if !self.started {
            self.started = true;
            self.buffering_done = false;
            self.next_seq = seq;
            self.queue.insert(seq, item);
            return;
        }
        if !self.buffering_done {
            // While prebuffering, earlier out-of-order packets pull the start cursor back.
            self.next_seq = self.next_seq.min(seq);
            self.queue.entry(seq).or_insert(item);
            return;
        }
        if seq < self.next_seq {
            return;
        }
        if seq - self.next_seq > self.max_window_frames {
            self.reset_to(seq, item);
            return;
        }
        self.queue.entry(seq).or_insert(item);
    }

    /// Polls the next playout frame.
    pub fn pop(&mut self) -> PopOutcome<T> {
        if !self.started {
            return PopOutcome::Empty;
        }
        if !self.buffering_done {
            if self.queue.len() < self.target_delay_frames {
                return PopOutcome::Empty;
            }
            self.buffering_done = true;
        }
        if self.queue.is_empty() {
            return PopOutcome::Empty;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        match self.queue.remove(&seq) {
            Some(item) => PopOutcome::Ready(item),
            None => PopOutcome::Missing,
        }
    }

    /// True when the next expected frame is already buffered or enough ahead frames
    /// have arrived past a gap that playout should advance (emitting PLC if needed).
    pub fn ready_to_advance(&self) -> bool {
        if !self.started || self.queue.is_empty() {
            return false;
        }
        self.queue.contains_key(&self.next_seq)
            || (self.buffering_done && self.queue.len() >= self.target_delay_frames)
    }

    /// Clears queued packets and resets playout synchronization.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.started = false;
        self.buffering_done = false;
        self.next_seq = 0;
    }

    /// Forces draining of remaining buffered items when an explicit end-of-speech arrives.
    pub fn flush_next(&mut self) -> PopOutcome<T> {
        if !self.queue.is_empty() {
            self.buffering_done = true;
        }
        self.pop()
    }

    fn reset_to(&mut self, seq: u64, item: T) {
        self.queue.clear();
        self.started = true;
        self.buffering_done = false;
        self.next_seq = seq;
        self.queue.insert(seq, item);
    }
}

impl<T> Default for JitterBuffer<T> {
    fn default() -> Self {
        Self::new(2, 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_out_of_order_packets_and_ignores_duplicates() {
        let mut jb = JitterBuffer::new(2, 16);
        jb.push(10, "a");
        assert_eq!(jb.pop(), PopOutcome::Empty); // still prebuffering

        jb.push(12, "c");
        assert_eq!(jb.pop(), PopOutcome::Ready("a")); // seq 10
        jb.push(11, "b");
        jb.push(11, "b_dup");
        jb.push(10, "a_late");
        assert_eq!(jb.pop(), PopOutcome::Ready("b")); // seq 11
        assert_eq!(jb.pop(), PopOutcome::Ready("c")); // seq 12
        assert_eq!(jb.pop(), PopOutcome::Empty);
    }

    #[test]
    fn signals_missing_for_packet_loss_gap() {
        let mut jb = JitterBuffer::new(2, 16);
        jb.push(1, "p1");
        jb.push(3, "p3");
        assert_eq!(jb.pop(), PopOutcome::Ready("p1"));
        assert_eq!(jb.pop(), PopOutcome::Missing);
        assert_eq!(jb.pop(), PopOutcome::Ready("p3"));
    }

    #[test]
    fn resyncs_on_large_sequence_jump() {
        let mut jb = JitterBuffer::new(1, 8);
        jb.push(1, "old");
        assert_eq!(jb.pop(), PopOutcome::Ready("old"));

        jb.push(50, "new1");
        assert_eq!(jb.pop(), PopOutcome::Ready("new1"));
    }

    #[test]
    fn flush_next_drains_partially_buffered_tail() {
        let mut jb = JitterBuffer::new(3, 16);
        jb.push(1, "only_one");
        assert_eq!(jb.pop(), PopOutcome::Empty);
        assert_eq!(jb.flush_next(), PopOutcome::Ready("only_one"));
        assert_eq!(jb.flush_next(), PopOutcome::Empty);
    }
}
