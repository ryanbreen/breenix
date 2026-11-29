//! Out-of-order payload and FIN state for the TCP receive half.
use super::super::packet::{Fragment, Fragments};
use super::{seq_lt, RxRefusal};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SACK_BLOCKS: usize = 4;
const SACK_KIND: u8 = 5;

// A queued span owns one global charge even if it shares frame backing.
static GAP_SPANS: AtomicUsize = AtomicUsize::new(0);
const COUNT_MASK: u64 = 63;
const NO_TRIM: u64 = COUNT_MASK;
const TRIM_SHIFT: u32 = 6;
const OWNER_SHIFT: u32 = 12;
const MAX_HOLDERS: usize = 64;

// Each live holder publishes its incarnation, span count and pending trim
// target in one word. A request can only modify the observed incarnation.
static HOLDERS: [AtomicU64; MAX_HOLDERS] = [const { AtomicU64::new(0) }; MAX_HOLDERS];

fn request_trim(slot: usize, observed: u64, share: usize) {
    let owner = observed >> OWNER_SHIFT;
    let marked = HOLDERS[slot].fetch_update(Ordering::AcqRel, Ordering::Acquire, |word| {
        let target = (word >> TRIM_SHIFT) & COUNT_MASK;
        (word >> OWNER_SHIFT == owner && (word & COUNT_MASK) > share as u64).then(|| {
            (word & !(COUNT_MASK << TRIM_SHIFT)) | (target.min(share as u64) << TRIM_SHIFT)
        })
    });
    if marked.is_ok() {
        super::note_timer_deadline(super::now_ms());
    }
}

pub(super) struct Span {
    pub seq: u32,
    pub bytes: Fragment,
    arrival: u64,
}

impl Span {
    fn end(&self) -> u32 {
        self.seq.wrapping_add(self.bytes.len() as u32)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        GAP_SPANS.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Pending {
    // In sequence order, disjoint, and within one receive window of RCV.NXT.
    spans: Vec<Span>,
    arrival: u64,
    holder: Option<usize>,
    pub fin: Option<u32>,
}

impl Pending {
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty() && self.fin.is_none()
    }

    pub fn next_seq(&self) -> Option<u32> {
        self.spans.first().map(|span| span.seq)
    }

    pub fn take_front(&mut self) -> Span {
        self.spans.remove(0)
    }

    /// Put back the unread suffix when publishing to the stream ran out of memory.
    pub fn restore_front(&mut self, mut span: Span, taken: usize) {
        span.bytes.trim_front(taken);
        span.seq = span.seq.wrapping_add(taken as u32);
        self.spans.insert(0, span);
    }

    /// Find the end of the data that can become contiguous with the incoming
    /// segment. Adjacent saved spans can extend it beyond that segment.
    pub fn contiguous_spans(&self, mut end: u32) -> usize {
        let mut count = 0;
        for span in &self.spans {
            if seq_lt(end, span.seq) {
                break;
            }
            count += 1;
            if seq_lt(end, span.end()) {
                end = span.end();
            }
        }
        count
    }

    /// The leading spans that end at or before `end`, and the start of the
    /// first span that does not.
    pub fn covered(&self, end: u32) -> (usize, Option<u32>) {
        let count = self
            .spans
            .iter()
            .take_while(|span| !seq_lt(end, span.end()))
            .count();
        (count, self.spans.get(count).map(|span| span.seq))
    }

    /// The stream now holds the bytes before `end`: drop the spans they
    /// cover and the front of a span they reach into.
    pub fn discard_through(&mut self, end: u32) {
        let (count, _) = self.covered(end);
        self.spans.drain(..count);
        if let Some(span) = self.spans.first_mut() {
            if seq_lt(span.seq, end) {
                span.bytes.trim_front(end.wrapping_sub(span.seq) as usize);
                span.seq = end;
            }
        }
    }

    /// Give up the highest queued span (RFC 2018 §8: SACKed data not yet
    /// acknowledged cumulatively may be discarded). Later SACK blocks are
    /// built from the spans left, so they stop naming it.
    pub fn discard_last(&mut self) {
        self.spans.pop();
    }

    pub fn refresh_holder(&mut self) {
        let Some(slot) = self.holder else {
            return;
        };
        let count = self.spans.len();
        if count == 0 {
            HOLDERS[slot].store(0, Ordering::Release);
            self.holder = None;
        } else {
            let _ = HOLDERS[slot].fetch_update(Ordering::Release, Ordering::Relaxed, |word| {
                Some((word & !COUNT_MASK) | count as u64)
            });
        }
    }

    pub fn trim_requested(&mut self) {
        if let Some(slot) = self.holder {
            let word = HOLDERS[slot].fetch_or(NO_TRIM << TRIM_SHIFT, Ordering::AcqRel);
            let target = ((word >> TRIM_SHIFT) & COUNT_MASK) as usize;
            self.spans.truncate(target);
            self.refresh_holder();
        }
    }

    /// Save every uncovered span within this socket's share and the atomic
    /// global limit. Pressure requests a trim on the holder's own next pass.
    pub fn insert(
        &mut self,
        seq: u32,
        payload: &Fragments,
        limit: usize,
        shared_limit: usize,
        incarnation: u64,
    ) -> Result<(), RxRefusal> {
        if shared_limit == 0 {
            return Err(RxRefusal::GapShare);
        }
        let own_slot = self.holder;
        let mut holders = 1;
        let mut largest = None;
        let mut largest_len = 0;
        for (slot, hint) in HOLDERS.iter().enumerate() {
            let word = hint.load(Ordering::Acquire);
            let len = (word & COUNT_MASK) as usize;
            if len != 0 {
                holders += usize::from(Some(slot) != own_slot);
                if len > largest_len {
                    largest = Some((slot, word));
                    largest_len = len;
                }
            }
        }
        let share = (shared_limit / holders).max(1);
        if own_slot.is_none() {
            let word = (incarnation << OWNER_SHIFT) | (NO_TRIM << TRIM_SHIFT);
            self.holder = HOLDERS.iter().position(|hint| {
                hint.compare_exchange(0, word, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            });
            if self.holder.is_none() {
                if let Some((slot, word)) = largest {
                    request_trim(slot, word, share);
                }
                return Err(RxRefusal::GapShare);
            }
        }
        let arrival = self.arrival.saturating_add(1);
        let mut next = seq;
        let mut exhausted = false;
        let staged = payload.iter().try_for_each(|piece| {
            let result = self.stage_spans(next, piece, limit, share, shared_limit, &mut exhausted);
            next = next.wrapping_add(piece.len() as u32);
            result
        });
        if let Err(refusal) = staged {
            if exhausted || GAP_SPANS.load(Ordering::Acquire) >= shared_limit {
                if let Some((slot, word)) = largest {
                    request_trim(slot, word, share);
                }
            }
            // An arrival tag of zero marks the private additions made above.
            self.spans.retain(|span| span.arrival != 0);
            self.refresh_holder();
            return Err(refusal);
        }
        self.arrival = arrival;
        let end = seq.wrapping_add(payload.len() as u32);
        for span in self.spans.iter_mut().skip_while(|span| !seq_lt(seq, span.end())) {
            if !seq_lt(span.seq, end) {
                break;
            }
            span.arrival = arrival;
        }
        self.refresh_holder();
        Ok(())
    }

    fn stage_spans(
        &mut self,
        mut seq: u32,
        payload: &Fragment,
        limit: usize,
        share: usize,
        shared_limit: usize,
        exhausted: &mut bool,
    ) -> Result<(), RxRefusal> {
        let mut offset = 0;
        let mut index = self.spans.partition_point(|span| !seq_lt(seq, span.end()));
        while offset < payload.len() {
            let left = payload.len() - offset;
            let uncovered = match self.spans.get(index) {
                Some(span) if !seq_lt(seq, span.seq) => {
                    let skip = left.min(span.end().wrapping_sub(seq) as usize);
                    seq = seq.wrapping_add(skip as u32);
                    offset += skip;
                    index += 1;
                    continue;
                }
                Some(span) => left.min(span.seq.wrapping_sub(seq) as usize),
                None => left,
            };
            if self.spans.len() >= limit {
                return Err(RxRefusal::Slot);
            }
            if self.spans.len() >= share {
                return Err(RxRefusal::GapShare);
            }
            self.spans.try_reserve(1).map_err(|_| RxRefusal::Metadata)?;
            if GAP_SPANS.fetch_update(Ordering::AcqRel, Ordering::Relaxed, |count| {
                (count < shared_limit).then_some(count + 1)
            }).is_err() {
                *exhausted = true;
                return Err(RxRefusal::GapShare);
            }
            let bytes = payload.slice(offset..offset + uncovered);
            self.spans.insert(index, Span { seq, bytes, arrival: 0 });
            seq = seq.wrapping_add(uncovered as u32);
            offset += uncovered;
            index += 1;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// RFC 2018 §4. Join adjacent spans for the wire and report the newest
    /// contiguous blocks first, including the block that elicited this ACK.
    pub fn sack_option<'a>(&self, encoded: &'a mut [u8; 36]) -> &'a [u8] {
        #[derive(Copy, Clone, Default)]
        struct Block {
            start: u32,
            end: u32,
            arrival: u64,
        }
        let mut blocks = [Block::default(); SACK_BLOCKS];
        let mut spans = self.spans.iter().peekable();
        while let Some(span) = spans.next() {
            let mut block = Block {
                start: span.seq,
                end: span.end(),
                arrival: span.arrival,
            };
            while let Some(next) = spans.next_if(|next| next.seq == block.end) {
                block.end = next.end();
                block.arrival = block.arrival.max(next.arrival);
            }
            if let Some(place) = blocks
                .iter()
                .position(|other| other.arrival <= block.arrival)
            {
                blocks[place..].rotate_right(1);
                blocks[place] = block;
            }
        }
        let count = blocks.iter().take_while(|block| block.arrival != 0).count();
        if count == 0 {
            return &[];
        }
        let end = 2 + count * 8;
        encoded[0] = SACK_KIND;
        encoded[1] = end as u8;
        for (option, block) in encoded[2..end].chunks_exact_mut(8).zip(blocks) {
            option[..4].copy_from_slice(&block.start.to_be_bytes());
            option[4..].copy_from_slice(&block.end.to_be_bytes());
        }
        &encoded[..end + 2] // Two zero bytes end the option list and align it.
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(slot) = self.holder {
            HOLDERS[slot].store(0, Ordering::Release);
        }
    }
}
