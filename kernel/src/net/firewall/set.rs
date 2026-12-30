//! nftables' sets of addresses, ports, and the like, and its maps from those to
//! verdicts.
//!
//! The keys are in order, one after another, so a packet's is found by halving.
//! A set of intervals has a marker where each begins and one where it is over,
//! which is the first key after it. A key is in the set when the last marker at
//! or before it is a beginning. `disorder` finds markers that do not alternate.
//!
//! An element whose time is over is not in the set, and goes when the set is
//! next changed.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cmp::Ordering;

use super::expr::{Verdict, REGISTERS};
use super::wire::{copied, Fault};
use crate::syscall::errno::{EEXIST, ENFILE, ENOENT, ENOMEM};

// A set's flags. Those of the rest are of sets that this kernel does not have.
pub const ANONYMOUS: u32 = 1;
pub const CONSTANT: u32 = 2;
pub const INTERVAL: u32 = 4;
pub const MAP: u32 = 8;
pub const TIMEOUT: u32 = 16;
/// The key is several values in a row.
pub const CONCAT: u32 = 128;
// An element's flags.
/// The first key after an interval, and no element of its own.
pub const END: u32 = 1;
/// Every key that no other element has.
pub const EVERY: u32 = 2;

pub type Key = [u8; REGISTERS];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Element {
    pub end: bool,
    pub verdict: Option<Verdict>,
    /// How long it stays in milliseconds, and when that is over, or 0 for both
    /// when it stays for good.
    pub timeout: u64,
    pub expires: u64,
    pub userdata: Option<Arc<Vec<u8>>>,
}

impl Element {
    fn is_over(&self, now: u64) -> bool {
        self.expires != 0 && self.expires <= now
    }
}

/// An element to add, and where in its message it is.
pub struct New {
    pub key: Key,
    pub element: Element,
    pub at: u32,
}

#[derive(Debug, Default)]
pub struct Set {
    pub name: Vec<u8>,
    pub handle: u64,
    pub flags: u32,
    pub key_type: u32,
    pub key_len: usize,
    /// It is a map, whose data is of this type.
    pub data_type: u32,
    pub userdata: Vec<u8>,
    pub policy: Option<u32>,
    /// Milliseconds: how long an element stays when it does not say so, and how
    /// often those that are over are to go.
    pub timeout: u64,
    pub collect: u32,
    /// The most elements, or 0.
    pub size: u32,
    /// A rule looks into it, and it is that rule's alone.
    pub bound: bool,
    pub(super) keys: Vec<u8>,
    pub(super) elements: Vec<Element>,
    /// The element for every key that no other has.
    pub every: Option<Element>,
}

impl Set {
    /// A copy to change, without the elements whose time is over.
    pub fn copy(&self, now: u64) -> Result<Self, i32> {
        let mut copy = Self {
            name: copied(&self.name)?,
            userdata: copied(&self.userdata)?,
            keys: Vec::new(),
            elements: Vec::new(),
            every: self.every.clone().filter(|every| !every.is_over(now)),
            ..*self
        };
        copy.reserve(self.elements.len())?;
        for (at, element) in self.elements.iter().enumerate() {
            if !element.is_over(now) {
                copy.push(self.key(at), element.clone());
            }
        }
        Ok(copy)
    }

    /// Room for `count` more elements.
    fn reserve(&mut self, count: usize) -> Result<(), i32> {
        self.keys.try_reserve(count * self.key_len).map_err(|_| ENOMEM)?;
        self.elements.try_reserve(count).map_err(|_| ENOMEM)
    }

    fn push(&mut self, key: &[u8], element: Element) {
        self.keys.extend_from_slice(key);
        self.elements.push(element);
    }

    pub fn is(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// The elements and the markers.
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// The elements without the markers of an interval's end, as a list counts
    /// them.
    pub fn count(&self) -> u32 {
        self.elements.iter().filter(|element| !element.end).count() as u32
    }

    pub fn key(&self, at: usize) -> &[u8] {
        &self.keys[at * self.key_len..][..self.key_len]
    }

    /// The element at a place, unless its time is over.
    pub fn element(&self, at: usize, now: u64) -> Option<(&[u8], &Element)> {
        let element = self.elements.get(at).filter(|element| !element.is_over(now))?;
        Some((self.key(at), element))
    }

    /// The end of one interval is before the beginning of the next at the same
    /// key.
    fn order(&self, at: usize, key: &[u8], end: bool) -> Ordering {
        self.key(at).cmp(key).then(end.cmp(&self.elements[at].end))
    }

    /// The place of the marker or element, or where it would be.
    fn find(&self, key: &[u8], end: bool) -> Result<usize, usize> {
        let (mut low, mut high) = (0, self.elements.len());
        while low < high {
            let middle = low + (high - low) / 2;
            match self.order(middle, key, end) {
                Ordering::Less => low = middle + 1,
                Ordering::Equal => return Ok(middle),
                Ordering::Greater => high = middle,
            }
        }
        Err(low)
    }

    /// The place of the element that has `key`, which is as long as the set's.
    fn holding(&self, key: &[u8], now: u64) -> Option<usize> {
        let at = match self.find(key, false) {
            Ok(at) => at,
            // The marker before it, which is the interval's that it may be in.
            Err(next) if self.is(INTERVAL) => next.checked_sub(1)?,
            Err(_) => return None,
        };
        let element = &self.elements[at];
        (!element.end && !element.is_over(now)).then_some(at)
    }

    /// What the set says of `key`: None when it does not have it, and else the
    /// verdict of a map. Runs for packets.
    pub fn look(&self, key: &[u8], now: u64) -> Option<Option<Verdict>> {
        if key.len() != self.key_len {
            return None;
        }
        let element = match self.holding(key, now) {
            Some(at) => &self.elements[at],
            None => self.every.as_ref().filter(|every| !every.is_over(now))?,
        };
        Some(element.verdict)
    }

    /// Whether time matters to what `look` says.
    pub fn is_timed(&self) -> bool {
        self.is(TIMEOUT)
    }

    /// The element that `nft get element` asks for: the one that has `key`, or
    /// the marker after the interval that ends before it.
    pub fn get(&self, key: &[u8], end: bool, now: u64) -> Option<usize> {
        if !end {
            return self.holding(key, now);
        }
        let from = self.find(key, true).unwrap_or_else(|at| at);
        self.elements[from..].first().filter(|element| element.end).map(|_| from)
    }

    /// Add elements. One that is there already stays as it is, and is a fault
    /// when `only_new`, or when it says something else. The set is as it was
    /// after a fault. Gives the new ones, in order.
    pub fn add(&mut self, mut new: Vec<New>, only_new: bool, now: u64) -> Result<Vec<New>, Fault> {
        let len = self.key_len;
        // The first of two alike stays first, as if they came one by one.
        new.sort_unstable_by(|a, b| {
            a.key[..len].cmp(&b.key[..len]).then(b.element.end.cmp(&a.element.end)).then(a.at.cmp(&b.at))
        });
        let mut over = Vec::new();
        let mut before: Option<(Key, bool, Option<Verdict>)> = None;
        let mut result = Ok(());
        new.retain(|item| {
            let there = match self.find(&item.key[..len], item.element.end) {
                Ok(at) if self.elements[at].is_over(now) => {
                    if over.try_reserve(1).is_err() {
                        result = Err(ENOMEM.into());
                    } else {
                        over.push(at);
                    }
                    None
                }
                Ok(at) => Some(self.elements[at].verdict),
                Err(_) => None,
            };
            let twin = before.filter(|(key, end, _)| *key == item.key && *end == item.element.end);
            let Some(verdict) = there.or(twin.map(|(_, _, verdict)| verdict)) else {
                before = Some((item.key, item.element.end, item.element.verdict));
                return true;
            };
            if result.is_ok() && (only_new || verdict != item.element.verdict) {
                result = Err(Fault { errno: EEXIST, at: item.at });
            }
            false
        });
        result?;
        let count = new.iter().filter(|item| !item.element.end).count();
        if self.size != 0 && self.count() as usize - over.len().min(self.count() as usize) + count > self.size as usize {
            return Err(Fault { errno: ENFILE, at: new.last().map_or(0, |item| item.at) });
        }
        let mut merged = Self { key_len: len, ..Self::default() };
        merged.reserve(self.elements.len() + new.len())?;
        self.remove(over);
        let mut at = 0;
        for item in &new {
            let key = &item.key[..len];
            while at < self.elements.len() && self.order(at, key, item.element.end) == Ordering::Less {
                merged.push(self.key(at), self.elements[at].clone());
                at += 1;
            }
            merged.push(key, item.element.clone());
        }
        while at < self.elements.len() {
            merged.push(self.key(at), self.elements[at].clone());
            at += 1;
        }
        (self.keys, self.elements) = (merged.keys, merged.elements);
        Ok(new)
    }

    /// Take out the elements at `places`, which come in any order.
    pub fn remove(&mut self, mut places: Vec<usize>) {
        places.sort_unstable();
        let (len, mut places) = (self.key_len, places.into_iter().peekable());
        let (mut at, mut to) = (0, 0);
        let keys = &mut self.keys;
        self.elements.retain(|_| {
            let mut gone = false;
            while places.next_if(|&place| place == at).is_some() {
                gone = true;
            }
            if !gone {
                keys.copy_within(at * len..(at + 1) * len, to * len);
                to += 1;
            }
            at += 1;
            !gone
        });
        self.keys.truncate(to * len);
    }

    /// The place of an element that is there, or ENOENT.
    pub fn place(&self, key: &[u8], end: bool, now: u64) -> Result<usize, i32> {
        self.find(key, end).ok().filter(|&at| !self.elements[at].is_over(now)).ok_or(ENOENT)
    }


    /// Whether two intervals share a key, or one has an end and no beginning.
    /// In a set without a name nft leaves out the end of an interval that the
    /// next one follows at once.
    pub fn disorder(&self) -> bool {
        if !self.is(INTERVAL) {
            return false;
        }
        let mut open = false;
        // nft puts an end before the first interval of all.
        self.elements.iter().enumerate().any(|(at, element)| {
            let wrong = if element.end { !open && at != 0 } else { open && !self.is(ANONYMOUS) };
            open = !element.end;
            wrong
        })
    }

    /// The chains that a map's verdicts go to.
    pub fn targets(&self) -> impl Iterator<Item = u32> + '_ {
        self.elements.iter().chain(&self.every).filter_map(|element| element.verdict?.target())
    }
}
