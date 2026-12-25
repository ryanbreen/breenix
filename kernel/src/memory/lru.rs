//! The page cache's LRU approximation (E3 plan, sections 12.1 and 12.3).
//!
//! Two lists of file pages, `inactive` and `active`.
//!
//! The lists are threaded through per-page link words that the caller stores
//! ([`PageLinks`]; FrameMeta's `use` words in the kernel), so no list
//! operation allocates. Pages are named by an abstract number (the pfn).
//!
//! The module has no kernel dependency. The kernel supplies the zone lock.

/// The end of a list.
pub const NIL: u64 = u64::MAX;

pub const USED: u8 = todo!();
pub const ACTIVE_LIST: u8 = todo!();
pub const LISTED: u8 = todo!();
pub const HELD: u8 = todo!();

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

    pub fn examine_inactive<P: PageLinks>(&mut self, pages: &mut P, budget: usize, batch: &mut [u64]) -> usize {
        todo!()
    }

    pub fn give_back<P: PageLinks>(&mut self, pages: &mut P, page: u64, active: bool) -> Result<(), LruError> {
        todo!()
    }

    pub fn take_active<P: PageLinks>(&mut self, pages: &mut P, batch: &mut [u64]) -> usize {
        todo!()
    }

    pub fn retire<P: PageLinks>(&mut self, pages: &mut P, page: u64) -> Result<(), LruError> {
        todo!()
    }

    pub fn rebalance<P: PageLinks>(&mut self, pages: &mut P, budget: usize) -> usize {
        todo!()
    }
}

impl Default for Lru {
    fn default() -> Self {
        Lru::new()
    }
}

pub fn record_use<P: PageLinks>(pages: &P, page: u64) {
    todo!()
}
