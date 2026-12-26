//! Which sheet of paper an operation is for. A `Clear` puts a new sheet on the table, and the last one counts. What
//! takes several operations, as a picture that comes with a new drawing does, belongs to one sheet as a whole: when
//! somebody else's `Clear` comes between its parts, the host refuses the rest, so that no drawing is half of one picture
//! and half of another.
use crate::{coverage, wire::DrawOp};
use alloc::collections::BTreeMap;

/// Why the host refuses such a part.
pub const REPLACED: &[u8] = b"new-drawing";

/// The first part of a picture that comes with a new drawing: one bare pixel, which draws nothing. It says that the
/// gesture belongs to the sheet that its sender's own last `Clear` put down, whatever came since.
pub fn opening(gesture: u32) -> DrawOp {
    DrawOp::Letters { gesture, texture: 0, color: [255; 3], x: 0, y: 0, width: 1, height: 1, coverage: coverage::pack(&[0]).into() }
}

/// What one of the session's users did last.
#[derive(Clone, Copy, Default)]
struct Hand {
    /// The sheet that this user put down last.
    own: u64,
    /// The gesture whose parts come, and its sheet.
    gesture: u32,
    on: u64,
}
#[derive(Clone, Default)]
pub struct Sheets { top: u64, hands: BTreeMap<u8, Hand> }
impl Sheets {
    /// Take the next operation in the host's order. Returns whether it is for the sheet on top.
    pub fn takes(&mut self, peer: u8, op: &DrawOp) -> bool {
        let hand = self.hands.entry(peer).or_default();
        if *op == DrawOp::Clear {
            self.top += 1;
            hand.own = self.top;
            return true;
        }
        let Some(gesture) = op.gesture() else { return true };
        // One user's gestures come one after another.
        if hand.gesture != gesture {
            let on = if *op == opening(gesture) { hand.own } else { self.top };
            (hand.gesture, hand.on) = (gesture, on);
        }
        hand.on == self.top
    }
}
