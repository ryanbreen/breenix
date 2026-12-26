//! A carve from the boot range set, on one storage page with two ranges in it.
//! How ranges join the set is not here: it took Kani more than five minutes. A
//! plain test builds the set from every map of a few pages
//! (`tools/kmem-host-tests/tests/uefi_handoff.rs`).
use super::*;

const RANGES: usize = 2;
/// The most ranges after one carve.
const MOST: usize = RANGES + 1;

#[repr(align(4096))]
struct Backing(core::cell::UnsafeCell<[u8; PAGE_SIZE as usize]>);
// SAFETY: [local] each proof is one thread.
unsafe impl Sync for Backing {}
static BACKING: Backing = Backing(core::cell::UnsafeCell::new([0; PAGE_SIZE as usize]));

/// Any range of whole pages, not empty.
fn any_range() -> PhysRange {
    let (start, end): (u64, u64) = (kani::any(), kani::any());
    kani::assume(start % PAGE_SIZE == 0 && end % PAGE_SIZE == 0 && start < end);
    PhysRange::new(start, end)
}

/// Any set of `RANGES` ranges as the set keeps them, on a storage page
/// that lies in none of them.
fn any_set() -> RangeSet {
    let mut set = RangeSet::new();
    let phys: u64 = kani::any();
    kani::assume(phys % PAGE_SIZE == 0 && phys <= u64::MAX - PAGE_SIZE);
    set.append_page(phys, NonNull::new(BACKING.0.get().cast()).unwrap());
    let mut last = None;
    for index in 0..RANGES {
        let range = any_range();
        kani::assume(last.is_none_or(|end| end < range.start));
        kani::assume(phys < range.start || range.end <= phys);
        last = Some(range.end);
        *set.slot(index) = Entry { range, pending: false };
    }
    set.len = RANGES;
    set
}

fn holds(range: PhysRange, page: u64) -> bool {
    range.start <= page && page < range.end
}

fn has(set: &RangeSet, page: u64) -> bool {
    (0..MOST).any(|index| index < set.len && holds(set.entry(index).range, page))
}

fn is_sorted(set: &RangeSet) -> bool {
    set.len <= MOST && (0..MOST).all(|index| {
        let range = set.entry(index).range;
        index >= set.len || range.start < range.end && (index == 0 || set.entry(index - 1).range.end < range.start)
    })
}

/// What a carve gives was in the set and is not in it afterwards, and the set
/// loses nothing else.
#[kani::proof]
#[kani::unwind(5)]
fn a_carve_takes_its_pages_out_of_the_set() {
    let mut set = any_set();
    let page = kani::any();
    let before = has(&set, page);
    let (bytes, align, below): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
    match set.carve(bytes, align, below) {
        Ok(cut) => {
            assert!(cut.len() == bytes && cut.start % align == 0 && cut.end <= below);
            assert!(!holds(cut, page) || before);
            assert!(has(&set, page) == (before && !holds(cut, page)));
        }
        Err(_) => assert!(has(&set, page) == before),
    }
    assert!(is_sorted(&set));
}

/// Rounding a firmware range keeps only pages that lie in it whole.
#[kani::proof]
fn a_rounded_range_holds_only_whole_pages() {
    let (start, end): (u64, u64) = (kani::any(), kani::any());
    let range = align_in(PhysRange::new(start, end));
    let page: u64 = kani::any();
    kani::assume(page % PAGE_SIZE == 0 && holds(range, page));
    assert!(start <= page && page <= end - PAGE_SIZE);
}
