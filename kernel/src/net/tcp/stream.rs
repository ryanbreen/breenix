//! A TCP byte stream backed by immutable packet fragments.

use super::super::packet::{Fragment, Fragments};
use alloc::collections::VecDeque;

#[derive(Default)]
pub(super) struct Stream {
    fragments: VecDeque<Fragment>,
    len: usize,
}

impl Stream {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn fragment_count(&self) -> usize {
        self.fragments.len()
    }

    /// The entries the buffer holds memory for, used or not.
    #[cfg(test)]
    pub fn capacity(&self) -> usize {
        self.fragments.capacity()
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn try_reserve(&mut self, additional: usize) -> Result<(), ()> {
        self.fragments.try_reserve(additional).map_err(|_| ())
    }

    /// Append using space already reserved for the entire operation.
    pub fn push_reserved(&mut self, piece: Fragment) {
        assert!(self.fragments.len() < self.fragments.capacity());
        let len = piece.len();
        self.fragments.push_back(piece);
        self.len += len;
    }

    /// Take out the byte at `offset`, which `push_reserved` appended alone.
    pub fn remove_single(&mut self, offset: usize) {
        let mut start = 0;
        let at = self.fragments.iter().position(|piece| {
            let found = start == offset;
            start += piece.len();
            found
        });
        let piece = at.and_then(|at| self.fragments.remove(at));
        assert!(piece.is_some_and(|piece| piece.len() == 1));
        self.len -= 1;
    }

    pub fn clear(&mut self) {
        self.fragments.clear();
        self.len = 0;
    }

    pub fn consume(&mut self, mut count: usize) {
        debug_assert!(count <= self.len);
        self.len -= count;
        while count > 0 {
            let front = self.fragments.front_mut().unwrap();
            if front.len() > count {
                front.trim_front(count);
                break;
            }
            count -= front.len();
            self.fragments.pop_front();
        }
    }

    /// Visit the fragments intersecting the byte range.
    pub fn visit(
        &self,
        mut offset: usize,
        mut len: usize,
        mut visit: impl FnMut(&Fragment, core::ops::Range<usize>) -> Result<(), ()>,
    ) -> Result<(), ()> {
        debug_assert!(offset <= self.len && len <= self.len - offset);
        for piece in &self.fragments {
            if len == 0 {
                break;
            }
            if offset >= piece.len() {
                offset -= piece.len();
                continue;
            }
            let take = (piece.len() - offset).min(len);
            visit(piece, offset..offset + take)?;
            len -= take;
            offset = 0;
        }
        Ok(())
    }

    pub fn gather(&self, offset: usize, len: usize) -> Option<Fragments> {
        let mut selected = Fragments::new();
        self.visit(offset, len, |piece, range| {
            selected.try_push(piece.slice(range))
        })
        .ok()?;
        Some(selected)
    }

    pub fn prefix(&self, offset: usize, len: usize) -> Fragments {
        let mut selected = Fragments::new();
        // The reader copies one bounded snapshot at a time. A full snapshot
        // leaves the remaining bytes for its next pass.
        let _ = self.visit(offset, len, |piece, range| {
            selected.try_push(piece.slice(range))
        });
        selected
    }

    pub fn copy_to(&self, offset: usize, out: &mut [u8]) {
        let mut written = 0;
        self.visit(offset, out.len(), |piece, range| {
            let len = range.len();
            out[written..written + len].copy_from_slice(&piece.bytes()[range]);
            written += len;
            Ok(())
        })
        .unwrap();
    }
}
