//! What waits to go to a tab's program.

use std::collections::VecDeque;

/// The most that one write offers. The kernel copies all that a write offers before it knows
/// how much of it the terminal has room for, which is never more than this.
const PIECE: usize = 4096;

/// Send of `queue` what `write` takes now. It says how much it took, or None if it can take
/// nothing.
pub fn flush(queue: &mut VecDeque<u8>, mut write: impl FnMut(&[u8]) -> Option<usize>) {
    while !queue.is_empty() {
        let (first, _) = queue.as_slices();
        match write(&first[..first.len().min(PIECE)]) {
            None | Some(0) => break,
            Some(n) => { queue.drain(..n); }
        }
    }
}
