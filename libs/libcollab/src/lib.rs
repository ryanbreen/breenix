#![no_std]

//! Pure collaboration protocol types and framing.
pub mod coverage;
pub mod endpoint;
pub mod host;
pub mod queue;
#[cfg(feature = "net")]
pub mod net;
pub mod wire;

extern crate alloc;
pub mod peer;

/// Return the surviving drawing operations in their original global order.
pub fn live_ops(log: &[wire::Message]) -> alloc::vec::Vec<wire::Message> {
    let mut live: alloc::vec::Vec<wire::Message> = alloc::vec::Vec::new();
    for entry in log {
        if let wire::Message::Apply { peer, op, .. } = entry {
            if *op == wire::DrawOp::Undo {
                if let Some(index) = live.iter().rposition(
                    |m| matches!(m, wire::Message::Apply { peer: owner, .. } if owner == peer),
                ) {
                    let target = gesture_key(&live[index]);
                    live.retain(|m| gesture_key(m) != target);
                }
            } else {
                live.push(entry.clone());
            }
        }
    }
    live
}

/// If the last entry of `log` is an undo, let go of the letters that it took back: nobody can bring
/// them back, and they are most of what a log takes. One bare pixel stays of each, so that the log
/// has as many entries, for somebody who joins later too.
pub(crate) fn forget_undone(log: &mut [wire::Message]) {
    let Some((wire::Message::Apply { peer, op: wire::DrawOp::Undo, .. }, before)) = log.split_last_mut() else { return };
    let live = live_ops(before);
    let Some(undone) = live.iter().rev().find(|m| matches!(m, wire::Message::Apply { peer: owner, .. } if owner == peer)).and_then(gesture_key) else { return };
    for entry in before.iter_mut().filter(|entry| gesture_key(entry) == Some(undone)) {
        if let wire::Message::Apply { op: wire::DrawOp::Letters { width, height, coverage, .. }, .. } = entry {
            (*width, *height, *coverage) = (1, 1, coverage::pack(&[0]).into());
        }
    }
}

/// Drawing identity: segmented freehand gestures, textured ones, and a text's parts use the issuer's
/// first local id;
/// other drawing operations retain their unique global identity.
pub fn gesture_key(message: &wire::Message) -> Option<(u8, bool, u64)> {
    match message {
        wire::Message::Apply { peer, op: wire::DrawOp::StrokeSegment { gesture, .. } | wire::DrawOp::Textured { gesture, .. } | wire::DrawOp::Letters { gesture, .. }, .. } =>
            Some((*peer, true, u64::from(*gesture))),
        wire::Message::Apply { peer, global, .. } => Some((*peer, false, *global)),
        _ => None,
    }
}
