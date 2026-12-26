#![no_std]

//! Pure collaboration protocol types and framing.
pub mod coverage;
pub mod endpoint;
pub mod host;
pub mod queue;
#[cfg(feature = "net")]
pub mod net;
pub mod sheets;
pub mod wire;

extern crate alloc;
pub mod peer;

/// Which operations of a log count, those that no Undo took back, kept as the log grows.
#[derive(Clone, Default)]
pub struct Live {
    /// Their places in the log, in order.
    at: alloc::vec::Vec<usize>,
    /// What each user did that an Undo can take back, one after another: what its operations share, and the first of
    /// them.
    hands: alloc::collections::BTreeMap<u8, alloc::vec::Vec<(Key, usize)>>,
}
type Key = (u8, bool, u64);
impl Live {
    /// Take the last entry of `log`. For an Undo it gives the places of what that took back.
    pub fn take(&mut self, log: &[wire::Message]) -> alloc::vec::Vec<usize> {
        let Some(wire::Message::Apply { peer, op, .. }) = log.last() else { return Default::default() };
        let hand = self.hands.entry(*peer).or_default();
        if *op == wire::DrawOp::Undo {
            let Some((key, first)) = hand.pop() else { return Default::default() };
            let from = self.at.partition_point(|&at| at < first);
            let (gone, kept) = self.at.split_off(from).into_iter().partition(|&at| gesture_key(&log[at]) == Some(key));
            self.at.extend::<alloc::vec::Vec<usize>>(kept);
            return gone;
        }
        let at = log.len() - 1;
        if let Some(key) = gesture_key(&log[at]).filter(|key| hand.last().is_none_or(|(last, _)| last != key)) { hand.push((key, at)); }
        self.at.push(at);
        Default::default()
    }
    pub fn places(&self) -> &[usize] { &self.at }
    /// How often a user can undo.
    pub fn depth(&self, peer: u8) -> usize { self.hands.get(&peer).map_or(0, alloc::vec::Vec::len) }
}

/// Return the surviving drawing operations in their original global order.
pub fn live_ops(log: &[wire::Message]) -> alloc::vec::Vec<wire::Message> {
    let mut live = Live::default();
    for end in 1..=log.len() { live.take(&log[..end]); }
    live.places().iter().map(|&at| log[at].clone()).collect()
}

/// Let go of what an undo took back, by the places of it: nobody can bring it back, and points and letters are most of
/// what a log takes. An operation that draws nothing stays of each, so that the log has as many entries, for somebody
/// who joins later too.
pub(crate) fn forget(log: &mut [wire::Message], undone: &[usize]) {
    for &at in undone {
        if let wire::Message::Apply { op, .. } = &mut log[at] {
            if let Some(gesture) = op.gesture() { *op = wire::DrawOp::Begin { gesture }; }
        }
    }
}

/// What one Undo takes back: all operations of one gesture of one user, or an operation without a gesture alone.
pub fn gesture_key(message: &wire::Message) -> Option<(u8, bool, u64)> {
    match message {
        wire::Message::Apply { peer, global, op, .. } => Some(match op.gesture() {
            Some(gesture) => (*peer, true, u64::from(gesture)),
            None => (*peer, false, *global),
        }),
        _ => None,
    }
}
