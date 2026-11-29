//! Out-of-order payload and FIN state for the TCP receive half.
use super::super::packet::{Fragment, Fragments};
use super::seq_lt;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

const SACK_BLOCKS: usize = 4;
const SACK_KIND: u8 = 5;

// Gap admission runs under the TCP table lock. Charge each queued span
// conservatively, even when multiple spans refer to the same backing.
static GAP_SPANS: AtomicUsize = AtomicUsize::new(0);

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

    /// Save the whole segment's uncovered bytes, or leave every existing span
    /// and its SACK ordering alone. Arrival zero marks staged spans, which
    /// stay private under the TCP lock until they get their SACK order.
    pub fn insert(
        &mut self,
        seq: u32,
        payload: &Fragments,
        limit: usize,
        shared_limit: usize,
    ) -> Result<(), ()> {
        let available = shared_limit.saturating_sub(GAP_SPANS.load(Ordering::Relaxed));
        let limit = limit.min(self.spans.len() + available);
        let arrival = self.arrival.saturating_add(1);
        let mut next = seq;
        let staged = payload.iter().try_for_each(|piece| {
            let result = self.stage_spans(next, piece, limit);
            next = next.wrapping_add(piece.len() as u32);
            result
        });
        if staged.is_err() {
            self.spans.retain(|span| span.arrival != 0);
            return Err(());
        }
        self.arrival = arrival;
        let end = seq.wrapping_add(payload.len() as u32);
        for span in self.spans.iter_mut().skip_while(|span| !seq_lt(seq, span.end())) {
            if !seq_lt(span.seq, end) {
                break;
            }
            span.arrival = arrival;
        }
        Ok(())
    }

    fn stage_spans(&mut self, mut seq: u32, payload: &Fragment, limit: usize) -> Result<(), ()> {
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
                return Err(());
            }
            self.spans.try_reserve(1).map_err(|_| ())?;
            let bytes = payload.slice(offset..offset + uncovered);
            GAP_SPANS.fetch_add(1, Ordering::Relaxed);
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
