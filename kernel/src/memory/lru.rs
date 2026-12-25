//! The page cache's LRU approximation (E3 plan, sections 12.1 and 12.3).
//!
//! Two lists of file pages, `inactive` and `active`. A page enters `inactive`
//! at the head and is examined at the tail. If it was used since it entered,
//! it moves to `active`; otherwise the scan hands it to reclaim. So a file that
//! is read once passes through `inactive` alone and does not displace the pages
//! that are used again (Johnson and Shasha 1994, the 2Q algorithm). `active` is
//! a clock (Corbato 1968): from its tail, a used page goes round again and an
//! unused one goes back to `inactive`, when `active` outgrows its share.
//!
//! A use only sets a bit in the page ([`record_use`]); the scans read the bits.
//!
//! The lists are threaded through per-page link words that the caller stores
//! ([`PageLinks`]; FrameMeta's `use` words in the kernel), so no list
//! operation allocates. Pages are named by an abstract number (the pfn).
//!
//! The module has no kernel dependency. The kernel supplies the zone lock.

/// The end of a list.
pub const NIL: u64 = u64::MAX;

/// The page was used since a scan last looked at it.
pub const USED: u8 = 1 << 0;
/// The list the page is on is `active`. Set only beside [`LISTED`].
pub const ACTIVE_LIST: u8 = 1 << 1;
/// The page is on a list.
pub const LISTED: u8 = 1 << 2;
/// A scan took the page off its list, and its caller has it until
/// [`Lru::give_back`] or [`Lru::retire`]. Never set beside [`LISTED`].
pub const HELD: u8 = 1 << 3;

/// `active` may hold this many pages for each page of `inactive`. More leaves
/// a page too little time on `inactive` to be used again, and less gives a
/// file read once more of the cache.
const ACTIVE_SHARE: usize = 2;

/// One page's list links and LRU bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Links {
    pub prev: u64,
    pub next: u64,
    pub bits: u8,
}

impl Links {
    pub const UNLINKED: Links = Links {
        prev: NIL,
        next: NIL,
        bits: 0,
    };
}

/// Per-page link storage. The bits are one word of their own, apart from
/// `prev` and `next`.
pub trait PageLinks {
    fn links(&self, page: u64) -> Links;
    /// Store a page's links and bits. Only list operations call this, under
    /// the zone lock; the bits word is written with one atomic store.
    fn set_links(&mut self, page: u64, links: Links);
    /// Replace the page's bits word with `new` if it holds `current`, as one
    /// atomic compare-and-exchange of that word alone; on failure return the
    /// bits it holds.
    fn compare_exchange_bits(&self, page: u64, current: u8, new: u8) -> Result<(), u8>;
}

/// Why an LRU operation was refused; the lists are unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LruError {
    AlreadyListed,
    NotListed,
    NotHeld,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct List {
    head: u64,
    tail: u64,
    len: usize,
}

impl List {
    const EMPTY: List = List {
        head: NIL,
        tail: NIL,
        len: 0,
    };

    fn push_head<P: PageLinks>(&mut self, pages: &mut P, page: u64, bits: u8) {
        pages.set_links(
            page,
            Links {
                prev: NIL,
                next: self.head,
                bits,
            },
        );
        if self.head == NIL {
            self.tail = page;
        } else {
            let mut old = pages.links(self.head);
            old.prev = page;
            pages.set_links(self.head, old);
        }
        self.head = page;
        self.len += 1;
    }

    fn unlink<P: PageLinks>(&mut self, pages: &mut P, page: u64) -> Links {
        let links = pages.links(page);
        if links.prev == NIL {
            self.head = links.next;
        } else {
            let mut prev = pages.links(links.prev);
            prev.next = links.next;
            pages.set_links(links.prev, prev);
        }
        if links.next == NIL {
            self.tail = links.prev;
        } else {
            let mut next = pages.links(links.next);
            next.prev = links.prev;
            pages.set_links(links.next, next);
        }
        self.len -= 1;
        links
    }
}

/// The two lists of one zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lru {
    inactive: List,
    active: List,
}

impl Lru {
    pub const fn new() -> Lru {
        Lru {
            inactive: List::EMPTY,
            active: List::EMPTY,
        }
    }

    pub const fn inactive_len(&self) -> usize {
        self.inactive.len
    }

    pub const fn active_len(&self) -> usize {
        self.active.len
    }

    /// A new page enters `inactive` at its head, unreferenced.
    pub fn insert<P: PageLinks>(&mut self, pages: &mut P, page: u64) -> Result<(), LruError> {
        if pages.links(page).bits & (LISTED | HELD) != 0 {
            return Err(LruError::AlreadyListed);
        }
        self.inactive.push_head(pages, page, LISTED);
        Ok(())
    }

    /// Take a listed page off its list (truncation, unlink).
    pub fn remove<P: PageLinks>(&mut self, pages: &mut P, page: u64) -> Result<(), LruError> {
        let bits = pages.links(page).bits;
        if bits & LISTED == 0 {
            return Err(LruError::NotListed);
        }
        if bits & ACTIVE_LIST != 0 {
            self.active.unlink(pages, page);
        } else {
            self.inactive.unlink(pages, page);
        }
        pages.set_links(page, Links::UNLINKED);
        Ok(())
    }

    /// Look at up to `budget` pages from the tail of `inactive`, until `batch`
    /// is full. A used page moves to the head of `active`; the others are
    /// taken off the list, held for the caller, and named in `batch`, oldest
    /// first. Returns how many `batch` names. Every page looked at leaves
    /// `inactive`.
    pub fn examine_inactive<P: PageLinks>(&mut self, pages: &mut P, budget: usize, batch: &mut [u64]) -> usize {
        let mut held = 0;
        for _ in 0..budget {
            let page = self.inactive.tail;
            if page == NIL || held == batch.len() {
                break;
            }
            let bits = self.inactive.unlink(pages, page).bits;
            if bits & USED != 0 {
                self.active.push_head(pages, page, LISTED | ACTIVE_LIST);
            } else {
                hold(pages, page, 0);
                batch[held] = page;
                held += 1;
            }
        }
        held
    }

    /// Take pages from the tail of `active`, used or not, until `batch` is
    /// full, and hold them for the caller. Returns how many `batch` names.
    pub fn take_active<P: PageLinks>(&mut self, pages: &mut P, batch: &mut [u64]) -> usize {
        for (taken, slot) in batch.iter_mut().enumerate() {
            let page = self.active.tail;
            if page == NIL {
                return taken;
            }
            let bits = self.active.unlink(pages, page).bits;
            hold(pages, page, bits & USED);
            *slot = page;
        }
        batch.len()
    }

    /// Put a held page back, at the head of `active` or of `inactive`. A use
    /// recorded while it was held still counts.
    pub fn give_back<P: PageLinks>(&mut self, pages: &mut P, page: u64, active: bool) -> Result<(), LruError> {
        let bits = pages.links(page).bits;
        if bits & HELD == 0 {
            return Err(LruError::NotHeld);
        }
        let used = bits & USED;
        if active {
            self.active.push_head(pages, page, used | LISTED | ACTIVE_LIST);
        } else {
            self.inactive.push_head(pages, page, used | LISTED);
        }
        Ok(())
    }

    /// End the hold on a page that left the cache.
    pub fn retire<P: PageLinks>(&mut self, pages: &mut P, page: u64) -> Result<(), LruError> {
        if pages.links(page).bits & HELD == 0 {
            return Err(LruError::NotHeld);
        }
        pages.set_links(page, Links::UNLINKED);
        Ok(())
    }

    /// While `active` is over its share, look at up to `budget` pages from
    /// its tail: a used page goes to its head and loses the mark, and an
    /// unused one goes to the head of `inactive`. Returns how many it looked
    /// at.
    pub fn rebalance<P: PageLinks>(&mut self, pages: &mut P, budget: usize) -> usize {
        for looked in 0..budget {
            if self.active.len <= self.inactive.len * ACTIVE_SHARE {
                return looked;
            }
            let page = self.active.tail;
            let bits = self.active.unlink(pages, page).bits;
            if bits & USED != 0 {
                self.active.push_head(pages, page, LISTED | ACTIVE_LIST);
            } else {
                self.inactive.push_head(pages, page, LISTED);
            }
        }
        budget
    }
}

impl Default for Lru {
    fn default() -> Self {
        Lru::new()
    }
}

/// Mark an unlinked page as held, with `used` as its only other bit.
fn hold<P: PageLinks>(pages: &mut P, page: u64, used: u8) {
    pages.set_links(page, Links { bits: HELD | used, ..Links::UNLINKED });
}

/// Record that `page` was used. Takes no lock: a scan may move the page
/// between the read of its bits and the write, and the write then fails and is
/// tried on the new bits, so the scan's change stays. A page that is neither
/// listed nor held is left alone, because its word is no longer the cache's.
pub fn record_use<P: PageLinks>(pages: &P, page: u64) {
    let mut bits = pages.links(page).bits;
    while bits & USED == 0 && bits & (LISTED | HELD) != 0 {
        match pages.compare_exchange_bits(page, bits, bits | USED) {
            Ok(()) => return,
            Err(now) => bits = now,
        }
    }
}
