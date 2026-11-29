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

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn reserve(&mut self, additional: usize) -> Result<(), ()> {
        self.fragments.try_reserve(additional).map_err(|_| ())
    }

    pub fn push(&mut self, piece: Fragment) {
        self.len += piece.len();
        self.fragments.push_back(piece);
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
            selected.push(piece.slice(range))
        })
        .ok()?;
        Some(selected)
    }

    pub fn prefix(&self, offset: usize, len: usize) -> Fragments {
        let mut selected = Fragments::new();
        let _ = self.visit(offset, len, |piece, range| {
            selected.push(piece.slice(range))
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
