//! What the peer says it holds beyond the cumulative acknowledgement (RFC
//! 2018), and what that says of the rest (RFC 6675): which segments are lost,
//! how many bytes are still in the network, and which segment to send again.
use super::{seq_lt, TCP_OPT_END, TCP_OPT_NOP};

const TCP_OPT_SACK: u8 = 5;

/// Ranges beyond a hole that say the hole is lost, rather than late (RFC 6675
/// section 2, DupThresh).
const DUP_THRESHOLD: usize = 3;

/// The ranges kept apart. A block that would need one more is left out: the
/// peer names it again, and otherwise its bytes only go a second time.
const RANGES: usize = 32;

/// The blocks of a segment's SACK option, as (left edge, right edge).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Blocks {
    blocks: [(u32, u32); 4],
    count: usize,
}

impl Blocks {
    pub fn parse(mut options: &[u8]) -> Self {
        let mut found = Self::default();
        while let [kind, rest @ ..] = options {
            options = match *kind {
                TCP_OPT_END => break,
                TCP_OPT_NOP => rest,
                kind => {
                    let len = rest.first().map_or(0, |&len| usize::from(len));
                    if len < 2 || len > options.len() {
                        break;
                    }
                    if kind == TCP_OPT_SACK {
                        for block in options[2..len].chunks_exact(8).take(4) {
                            let edge = |at| {
                                u32::from_be_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]])
                            };
                            found.blocks[found.count] = (edge(0), edge(4));
                            found.count += 1;
                        }
                        break;
                    }
                    &options[len..]
                }
            };
        }
        found
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The first block says that something before `ack` arrived twice (RFC 2883).
    pub fn repeats(&self, ack: u32) -> bool {
        self.iter().next().is_some_and(|(_, right)| !seq_lt(ack, right))
    }

    fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.blocks[..self.count].iter().copied()
    }
}

/// The sender's scoreboard: ranges the peer holds, ascending, none touching
/// another, all beyond the oldest unacknowledged byte.
pub(super) struct Scoreboard {
    ranges: [(u32, u32); RANGES],
    count: usize,
    /// What lies in a hole before this has been sent again in this recovery
    /// (RFC 6675's HighRxt).
    resent_to: Option<u32>,
    /// The highest sequence number sent when the segment at the oldest hole
    /// last went, or later: what the peer holds beyond it left after that.
    oldest_sent_at: u32,
    /// The end of the segment a tail loss probe sent, until it is acknowledged:
    /// when that arrived, every hole before it is lost.
    probe: Option<u32>,
}

impl Scoreboard {
    pub fn new() -> Self {
        Self { ranges: [(0, 0); RANGES], count: 0, resent_to: None, oldest_sent_at: 0, probe: None }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The bytes held.
    pub fn held(&self) -> u32 {
        self.ranges[..self.count].iter().map(|range| range.1.wrapping_sub(range.0)).sum()
    }

    /// Forget everything: the peer may drop what it held (RFC 2018 section 8),
    /// so after a timeout nothing counts but the cumulative acknowledgement.
    pub fn clear(&mut self) {
        self.count = 0;
        self.resent_to = None;
        self.probe = None;
    }

    /// Take the blocks of an acknowledgement of `una`, with everything before
    /// `end` sent. True when they name bytes not known before.
    pub fn take(&mut self, blocks: &Blocks, una: u32, end: u32) -> bool {
        let mut news = false;
        // Measured from `una`, since `seq_lt` takes what is half the sequence
        // space beyond `end` for something before it.
        let at = |seq: u32| seq.wrapping_sub(una);
        for (left, right) in blocks.iter() {
            // One at or before the acknowledgement reports a duplicate (RFC
            // 2883), and one beyond `end` nothing this end sent.
            if left != una && at(left) < at(right) && at(right) <= at(end) {
                news |= self.add(left, right);
            }
        }
        news
    }

    fn add(&mut self, mut left: u32, mut right: u32) -> bool {
        let held = &self.ranges[..self.count];
        // The ranges that touch the block are `from..to`.
        let from = held.partition_point(|range| seq_lt(range.1, left));
        let to = held.partition_point(|range| !seq_lt(right, range.0));
        if from == to {
            if self.count == RANGES {
                return false;
            }
            self.ranges.copy_within(from..self.count, from + 1);
            self.count += 1;
        } else {
            let (first, last) = (held[from], held[to - 1]);
            if to - from == 1 && !seq_lt(left, first.0) && !seq_lt(first.1, right) {
                return false;
            }
            left = if seq_lt(first.0, left) { first.0 } else { left };
            right = if seq_lt(right, last.1) { last.1 } else { right };
            self.ranges.copy_within(to..self.count, from + 1);
            self.count -= to - from - 1;
        }
        self.ranges[from] = (left, right);
        true
    }

    /// A tail loss probe sent the segment that ends at `end`.
    pub fn probe(&mut self, end: u32) {
        self.probe = Some(end);
    }

    /// Every hole is lost: what is held has waited long enough for them.
    pub fn all_lost(&mut self) {
        self.probe = self.ranges[..self.count].last().map(|last| last.1);
    }

    pub fn probing(&self) -> bool {
        self.probe.is_some()
    }

    /// The cumulative acknowledgement moved to `una`, with everything before
    /// `end` sent. True when that covers a tail loss probe.
    pub fn advance(&mut self, una: u32, end: u32) -> bool {
        let gone = self.ranges[..self.count].partition_point(|range| !seq_lt(una, range.1));
        self.ranges.copy_within(gone..self.count, 0);
        self.count -= gone;
        self.oldest_sent_at = end;
        self.probe.take_if(|probe| !seq_lt(una, *probe)).is_some()
    }

    /// Recovery begins or ends: nothing has been sent again in it.
    pub fn restart(&mut self) {
        self.resent_to = None;
    }

    /// The segment before `seq` in a hole was sent again, with everything
    /// before `end` sent. `oldest` says that it was at the oldest hole.
    pub fn resent(&mut self, seq: u32, end: u32, oldest: bool) {
        if self.resent_to.is_none_or(|to| seq_lt(to, seq)) {
            self.resent_to = Some(seq);
        }
        if oldest {
            self.oldest_sent_at = end;
        }
    }

    /// Where the lost bytes end: those not held before this are lost, since
    /// the peer holds enough that was sent after them (RFC 6675's IsLost).
    fn lost_to(&self, una: u32, smss: u32) -> u32 {
        if let (Some(probe), Some(last)) = (self.probe, self.ranges[..self.count].last()) {
            if !seq_lt(last.1, probe) {
                // The probe left two round trips after what is before it.
                return last.0;
            }
        }
        let mut above = 0;
        for (at, &(left, right)) in self.ranges[..self.count].iter().enumerate().rev() {
            above += right.wrapping_sub(left);
            if self.count - at >= DUP_THRESHOLD || above > (DUP_THRESHOLD as u32 - 1) * smss {
                return left;
            }
        }
        una
    }

    /// The oldest unacknowledged byte is lost.
    pub fn oldest_lost(&self, una: u32, smss: u32) -> bool {
        seq_lt(una, self.lost_to(una, smss))
    }

    /// The oldest hole was sent again, and is lost again: the peer holds enough
    /// that was sent after it.
    pub fn oldest_lost_again(&self, una: u32, smss: u32) -> bool {
        self.held_since_resent(una, (DUP_THRESHOLD as u32 - 1) * smss)
    }

    /// In a recovery, the peer has something that was sent after the oldest
    /// hole last went, but too little to call that lost. Until that goes again,
    /// the repair of the hole before it is such a thing, whatever is held; with
    /// nothing held, one tail loss probe asks.
    pub fn oldest_late(&self, una: u32, smss: u32) -> bool {
        if self.oldest_resent(una) {
            self.held_since_resent(una, 0)
        } else if self.is_empty() {
            !self.probing()
        } else {
            !self.oldest_lost(una, smss)
        }
    }

    /// The oldest hole was sent again in this recovery.
    pub fn oldest_resent(&self, una: u32) -> bool {
        self.resent_to.is_some_and(|to| seq_lt(una, to))
    }

    fn held_since_resent(&self, una: u32, more_than: u32) -> bool {
        self.oldest_resent(una)
            && self.ranges[..self.count]
                .last()
                .is_some_and(|last| seq_lt(self.oldest_sent_at.wrapping_add(more_than), last.1))
    }

    /// The holes before the last range, as (first byte, end).
    fn holes(&self, una: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let held = &self.ranges[..self.count];
        let starts = core::iter::once(una).chain(held.iter().map(|range| range.1));
        starts.zip(held.iter().map(|range| range.0))
    }

    /// Bytes from `una` to `end` that are still in the network (RFC 6675's
    /// SetPipe): neither held nor lost, and those sent again.
    pub fn in_flight(&self, una: u32, end: u32, smss: u32) -> u32 {
        let lost_to = self.lost_to(una, smss);
        let last = self.ranges[..self.count].last().map_or(una, |range| range.1);
        let mut bytes = end.wrapping_sub(last);
        for (start, end) in self.holes(una) {
            if !seq_lt(start, lost_to) {
                bytes = bytes.wrapping_add(end.wrapping_sub(start));
            }
            if let Some(to) = self.resent_to.filter(|&to| seq_lt(start, to)) {
                let to = if seq_lt(to, end) { to } else { end };
                bytes = bytes.wrapping_add(to.wrapping_sub(start));
            }
        }
        bytes
    }

    /// The first lost bytes not sent again yet, as (first byte, length).
    pub fn next_lost(&self, una: u32, smss: u32) -> Option<(u32, u32)> {
        let lost_to = self.lost_to(una, smss);
        self.holes(una)
            .take_while(|&(start, _)| seq_lt(start, lost_to))
            .find_map(|(start, end)| {
                let from = self.resent_to.filter(|&to| seq_lt(start, to)).unwrap_or(start);
                seq_lt(from, end).then(|| (from, end.wrapping_sub(from).min(smss)))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u32 = 1000;
    /// The first byte sent, so that the sequence numbers wrap.
    const UNA: u32 = 0u32.wrapping_sub(5 * S);

    fn at(n: u32) -> u32 {
        UNA.wrapping_add(n * S)
    }

    /// A scoreboard after acknowledgements of `UNA`, each naming one range of
    /// segments, with 40 segments sent.
    fn holding(ranges: &[(u32, u32)]) -> Scoreboard {
        let mut board = Scoreboard::new();
        for &(from, to) in ranges {
            let mut option = [0; 12];
            option[..4].copy_from_slice(&[1, 1, 5, 10]);
            option[4..8].copy_from_slice(&at(from).to_be_bytes());
            option[8..].copy_from_slice(&at(to).to_be_bytes());
            assert!(board.take(&Blocks::parse(&option), UNA, at(40)), "{from}..{to} is news");
        }
        board
    }

    #[test]
    fn ranges_in_any_order_join_where_they_touch() {
        let mut board = holding(&[(8, 9), (2, 3), (5, 6), (6, 8), (12, 13), (4, 14)]);
        assert_eq!(board.ranges[..board.count], [(at(2), at(3)), (at(4), at(14))]);
        assert!(!board.add(at(5), at(9)), "known already");
        board.advance(at(4), at(40));
        assert_eq!(board.ranges[..board.count], [(at(4), at(14))]);
    }

    #[test]
    fn what_three_ranges_or_more_than_two_segments_follow_is_lost() {
        assert!(!holding(&[(1, 3)]).oldest_lost(UNA, S));
        assert!(holding(&[(1, 4)]).oldest_lost(UNA, S));
        // The hole before the last of four short ranges is not lost yet, and
        // neither is the one before.
        let mut board = holding(&[(1, 2), (3, 4), (5, 6), (7, 8)]);
        assert_eq!(board.lost_to(UNA, S), at(3));
        assert_eq!(board.in_flight(UNA, at(10), S), 4 * S, "two late ones, and two after all");
        assert_eq!(board.next_lost(UNA, S), Some((UNA, S)));
        board.resent(at(1), at(10), true);
        assert_eq!(board.in_flight(UNA, at(10), S), 5 * S);
        assert_eq!(board.next_lost(UNA, S), Some((at(2), S)));
        board.resent(at(3), at(10), false);
        assert_eq!(board.next_lost(UNA, S), None);
        // What was sent after the oldest went again arrives, and it does not.
        assert!(!board.oldest_lost_again(UNA, S));
        board.add(at(10), at(13));
        assert!(board.oldest_lost_again(UNA, S));
    }

    #[test]
    fn a_block_beyond_what_was_sent_or_before_the_acknowledgement_says_nothing() {
        let mut board = Scoreboard::new();
        let blocks = Blocks { blocks: [(at(30), at(41)), (UNA, at(1)), (at(3), at(2)), (0, 0)], count: 3 };
        assert!(!board.take(&blocks, UNA, at(40)));
        assert!(board.is_empty());
        // More than half the sequence space beyond the end compares as before it.
        let mut board = holding(&[(1, 2)]);
        let block = (UNA.wrapping_add((1 << 31) - 1), at(41).wrapping_add(1 << 31));
        let blocks = Blocks { blocks: [block, (0, 0), (0, 0), (0, 0)], count: 1 };
        assert!(!board.take(&blocks, UNA, at(40)));
        assert_eq!(board.ranges[..board.count], [(at(1), at(2))]);
    }
}
