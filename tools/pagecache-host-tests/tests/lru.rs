//! E3-1: the two-list LRU scan (plan sections 8.3 and 12.1).
use std::cell::Cell;
use std::collections::BTreeSet;

use pagecache_host_tests::lru::{record_use, Links, Lru, LruError, PageLinks, HELD, USED};
use pagecache_host_tests::Lcg;

/// Link words for pages 0..n, as FrameMeta's `use` words hold them.
struct Pages(Vec<Cell<Links>>);

impl PageLinks for Pages {
    fn links(&self, page: u64) -> Links {
        self.0[page as usize].get()
    }

    fn set_links(&mut self, page: u64, links: Links) {
        self.0[page as usize].set(links);
    }

    fn compare_exchange_bits(&self, page: u64, current: u8, new: u8) -> Result<(), u8> {
        let word = &self.0[page as usize];
        let mut links = word.get();
        if links.bits != current {
            return Err(links.bits);
        }
        links.bits = new;
        word.set(links);
        Ok(())
    }
}

const CAPACITY: usize = 256;
const WORKING_SET: u64 = 64;
const STREAM_BASE: u64 = 1000;
const STREAM_LEN: u64 = 10 * CAPACITY as u64;

/// A cache of `CAPACITY` pages under the LRU. A miss reclaims through the
/// scan when full, evicting everything it isolates, then inserts.
struct Cache {
    lru: Lru,
    pages: Pages,
    resident: BTreeSet<u64>,
    evicted: Vec<u64>,
}

impl Cache {
    fn new() -> Cache {
        Cache {
            lru: Lru::new(),
            pages: Pages(vec![Cell::new(Links::UNLINKED); (STREAM_BASE + STREAM_LEN) as usize]),
            resident: BTreeSet::new(),
            evicted: Vec::new(),
        }
    }

    fn access(&mut self, page: u64) {
        if self.resident.contains(&page) {
            record_use(&self.pages, page);
            return;
        }
        while self.resident.len() >= CAPACITY {
            self.lru.rebalance(&mut self.pages, 32);
            let mut batch = [0u64; 32];
            let n = self.lru.examine_inactive(&mut self.pages, 64, &mut batch);
            for &victim in &batch[..n] {
                assert_ne!(self.pages.links(victim).bits & HELD, 0);
                self.lru.retire(&mut self.pages, victim).unwrap();
                self.resident.remove(&victim);
                self.evicted.push(victim);
            }
        }
        self.lru.insert(&mut self.pages, page).unwrap();
        self.resident.insert(page);
        assert_eq!(self.lru.inactive_len() + self.lru.active_len(), self.resident.len());
    }
}

fn shuffled(rng: &mut Lcg, mut pages: Vec<u64>) -> Vec<u64> {
    for i in (1..pages.len()).rev() {
        pages.swap(i, rng.below(i as u64 + 1) as usize);
    }
    pages
}

#[test]
fn a_working_set_read_twice_survives_a_stream_ten_times_the_cache_seed_2c0ffee() {
    let mut rng = Lcg(0x2c0_ffee);
    let mut cache = Cache::new();
    for _ in 0..2 {
        for page in shuffled(&mut rng, (0..WORKING_SET).collect()) {
            cache.access(page);
        }
    }
    // The stream, read once, with an occasional re-read of the working set.
    for page in STREAM_BASE..STREAM_BASE + STREAM_LEN {
        cache.access(page);
        if rng.below(8) == 0 {
            cache.access(rng.below(WORKING_SET));
        }
    }
    let lost: Vec<_> = (0..WORKING_SET).filter(|p| !cache.resident.contains(p)).collect();
    assert!(lost.is_empty(), "working-set pages evicted: {lost:?}");
    // Only stream pages were evicted, oldest first.
    assert!(cache.evicted.len() as u64 >= STREAM_LEN - CAPACITY as u64);
    let mut expected = STREAM_BASE;
    for &page in &cache.evicted {
        assert_eq!(page, expected, "eviction order");
        expected += 1;
    }
}

#[test]
fn a_page_read_once_is_evicted_before_a_page_read_twice() {
    let mut cache = Cache::new();
    // Fill the cache with pages read once, except page 0, which is read twice
    // and is the oldest.
    cache.access(0);
    for page in 1..CAPACITY as u64 {
        cache.access(page);
    }
    cache.access(0);
    cache.access(STREAM_BASE);
    assert!(cache.resident.contains(&0));
    assert_eq!(cache.evicted.first(), Some(&1));

    // Without the second read, the oldest page goes first.
    let mut cold = Cache::new();
    for page in 0..=CAPACITY as u64 {
        cold.access(page);
    }
    assert_eq!(cold.evicted.first(), Some(&0));
}

fn lists(pages: usize) -> (Lru, Pages) {
    let mut lists = (Lru::new(), Pages(vec![Cell::new(Links::UNLINKED); pages]));
    for page in 0..pages as u64 {
        lists.0.insert(&mut lists.1, page).unwrap();
    }
    lists
}

/// Reclaim holds a page while it works on it without the zone lock.
#[test]
fn a_held_page_has_one_owner_and_keeps_its_uses() {
    let (mut lru, mut pages) = lists(3);
    let mut batch = [0; 2];
    assert_eq!(lru.examine_inactive(&mut pages, 8, &mut batch), 2);
    assert_eq!(batch, [0, 1]);
    assert_eq!(lru.insert(&mut pages, 0), Err(LruError::AlreadyListed));
    assert_eq!(lru.remove(&mut pages, 0), Err(LruError::NotListed));
    record_use(&pages, 0);
    lru.give_back(&mut pages, 0, false).unwrap();
    assert_eq!(lru.give_back(&mut pages, 0, false), Err(LruError::NotHeld));
    assert_eq!(lru.retire(&mut pages, 0), Err(LruError::NotHeld));
    lru.retire(&mut pages, 1).unwrap();
    // The use while it was held takes page 0 to `active`; page 2 had none.
    assert_eq!(lru.examine_inactive(&mut pages, 8, &mut batch), 1);
    assert_eq!((batch[0], lru.inactive_len(), lru.active_len()), (2, 0, 1));
    // A page that left the cache takes no more marks.
    record_use(&pages, 1);
    assert_eq!(pages.links(1), Links::UNLINKED);
}

/// The clock: a used page goes round once more, and an unused one goes back
/// to `inactive`, until `active` is within its share.
#[test]
fn only_unused_pages_leave_a_long_active_list() {
    let (mut lru, mut pages) = lists(12);
    for page in 0..12 {
        record_use(&pages, page);
    }
    let mut batch = [0; 12];
    assert_eq!(lru.examine_inactive(&mut pages, 12, &mut batch), 0);
    assert_eq!(lru.active_len(), 12);
    for page in 0..4 {
        record_use(&pages, page);
    }
    // Four used pages pass by, and four unused ones go: 8 for 4 is the share.
    assert_eq!(lru.rebalance(&mut pages, 100), 8);
    assert_eq!((lru.inactive_len(), lru.active_len()), (4, 8));
    assert!((0..4).all(|page| pages.links(page).bits & USED == 0));
    assert_eq!(lru.examine_inactive(&mut pages, 12, &mut batch), 4);
    assert_eq!(batch[..4], [4, 5, 6, 7]);
}

/// Reclaim may take `active` pages when `inactive` has none to give.
#[test]
fn active_pages_are_taken_oldest_first_with_their_marks() {
    let (mut lru, mut pages) = lists(3);
    for page in 0..3 {
        record_use(&pages, page);
    }
    lru.examine_inactive(&mut pages, 3, &mut [0; 3]);
    record_use(&pages, 1);
    let mut batch = [0; 8];
    assert_eq!(lru.take_active(&mut pages, &mut batch), 3);
    assert_eq!(batch[..3], [0, 1, 2]);
    assert_eq!([0, 1, 2].map(|page| pages.links(page).bits), [HELD, HELD | USED, HELD]);
    assert_eq!((lru.inactive_len(), lru.active_len()), (0, 0));
}
