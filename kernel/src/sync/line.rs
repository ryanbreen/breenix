//! Those who wait for a share of something, in the order in which they came.
//!
//! Each has a [`Place`] on its own stack: a ticket, taken as it came, and what
//! it asks for. The [`Line`] is kept under the lock of what is shared out, and
//! its owner asks who is [`older`](Line::older): a newer one takes nothing that
//! an older one still waits for. Any number can wait, and nothing is allocated,
//! for the wait can be one for memory.
//!
//! Pure computation, so the host tests compile this file as is.

use core::{
    marker::PhantomPinned,
    pin::Pin,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

type Link<T> = Option<NonNull<Place<T>>>;

pub struct Place<T> {
    ticket: u64,
    pub asks: T,
    waits: AtomicBool,
    /// Used only under the line's lock.
    next: core::cell::Cell<Link<T>>,
    _pinned: PhantomPinned,
}

impl<T> Place<T> {
    /// The place of one that comes now. The tickets are one count for all lines,
    /// so a place keeps its order from one line to the next.
    pub fn new(asks: T) -> Self {
        static TICKETS: AtomicU64 = AtomicU64::new(1);
        let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
        Self { ticket, asks, waits: AtomicBool::new(false), next: core::cell::Cell::new(None), _pinned: PhantomPinned }
    }

    pub fn ticket(&self) -> u64 {
        self.ticket
    }

    /// Whether it is in a line. One that joined and is in none was served.
    pub fn waits(&self) -> bool {
        self.waits.load(Ordering::Acquire)
    }
}

impl<T> Drop for Place<T> {
    fn drop(&mut self) {
        assert!(!self.waits(), "a place was dropped in its line");
    }
}

pub struct Line<T> {
    first: Link<T>,
}

// SAFETY: a line only reads what its places ask for, and their links, and it
// does so for whoever holds it.
unsafe impl<T: Sync> Send for Line<T> {}
// SAFETY: `next` is used only by the line's holder, and the rest is `Sync`.
unsafe impl<T: Sync> Sync for Place<T> {}

impl<T> Line<T> {
    pub const fn new() -> Self {
        Self { first: None }
    }

    fn places(&self) -> impl Iterator<Item = &Place<T>> {
        // SAFETY: a place in the line is pinned, and its drop does not return
        // while it is in one. It leaves only through `&mut self`.
        let at = |link: Link<T>| link.map(|place| unsafe { place.as_ref() });
        core::iter::successors(at(self.first), move |place| at(place.next.get()))
    }

    /// What those that wait ask for, the oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.places().map(|place| &place.asks)
    }

    /// What those that came before `place` and still wait ask for.
    pub fn older(&self, place: &Place<T>) -> impl Iterator<Item = &T> {
        let ticket = place.ticket;
        self.places().take_while(move |other| other.ticket < ticket).map(|other| &other.asks)
    }

    /// Change the link that leads to where `place` belongs.
    fn link(&mut self, place: &Place<T>, change: impl FnOnce(Link<T>) -> Link<T>) {
        match self.places().take_while(|other| other.ticket < place.ticket).last().map(|other| &other.next) {
            Some(next) => next.set(change(next.get())),
            None => self.first = change(self.first),
        }
    }

    /// Wait in the line, if `place` does not yet. True when it joined now.
    pub fn join(&mut self, place: Pin<&Place<T>>) -> bool {
        let place = place.get_ref();
        if place.waits.swap(true, Ordering::Relaxed) {
            return false;
        }
        self.link(place, |after| {
            place.next.set(after);
            Some(NonNull::from(place))
        });
        true
    }

    /// `place` waits no longer. True when it did until now.
    pub fn leave(&mut self, place: &Place<T>) -> bool {
        if !place.waits() {
            return false;
        }
        self.link(place, |here| {
            assert!(here == Some(NonNull::from(place)), "a place left a line that it is not in");
            place.next.take()
        });
        place.waits.store(false, Ordering::Release);
        true
    }

    /// Serve the oldest: take it out of the line, and say what it asked for. Its
    /// owner sees it by [`Place::waits`], and may be gone when this returns.
    pub fn serve(&mut self) -> Option<T>
    where
        T: Copy,
    {
        // SAFETY: as in `places`. Nothing uses the place after `leave`.
        let place = unsafe { self.first?.as_ref() };
        let asks = place.asks;
        self.leave(place);
        Some(asks)
    }
}
