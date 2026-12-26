//! One claim and one return of a frame, from every value that its state word,
//! its mapping count, its flags, and its order can have. Nothing else runs at
//! the same time: two plain tests run a return against a mapping in each order
//! of their steps (`tools/kmem-host-tests/tests/buddy_zones.rs`).
use super::*;

static PAGE: MetaPage = [const { FrameMeta::untracked() }; ENTRIES_PER_PAGE];
static SECTION: Section = {
    let mut pages = [None; PAGES_PER_SECTION];
    pages[0] = Some(&PAGE);
    Section(pages)
};
static LEAF: Leaf = {
    let mut sections = [None; SECTIONS_PER_LEAF];
    sections[0] = Some(&SECTION);
    Leaf(sections)
};
static ROOT: Root = {
    let mut leaves = [None; LEAVES_PER_ROOT];
    leaves[0] = Some(&LEAF);
    Root(leaves)
};
/// A directory over one metadata page.
static MAP: FrameMetaMap = {
    let mut map = FrameMetaMap::empty();
    map.top[0] = Some(&ROOT);
    map
};
const FRAME: u64 = 0;

/// The directory, with any words for `FRAME`.
fn any_frame() -> (&'static FrameMetaMap, &'static FrameMeta) {
    let meta = &PAGE[FRAME as usize];
    meta.state_gen.store(kani::any(), Ordering::Relaxed);
    meta.leaf_refs.store(kani::any(), Ordering::Relaxed);
    meta.flags.store(kani::any(), Ordering::Relaxed);
    meta.order.store(kani::any(), Ordering::Relaxed);
    (&MAP, meta)
}

fn word(meta: &FrameMeta) -> u32 {
    meta.state_gen.load(Ordering::Relaxed)
}

/// A claim succeeds exactly for a frame that nobody has and nothing maps, and
/// leaves it allocated. A claim that is refused changes nothing.
#[kani::proof]
#[kani::unwind(2)]
fn a_claimed_frame_was_free_and_unmapped() {
    let (map, meta) = any_frame();
    let (before, refs) = (word(meta), meta.leaf_refs());
    let may = matches!(before & STATE_MASK, ST_NEVER | ST_FREE) && refs == 0;
    match map.claim(FRAME, kani::any(), kani::any()) {
        Ok(generation) => {
            assert!(may && generation == (before >> 2) + 1 & GENERATION_MASK);
            assert!(word(meta) == generation << 2 | ST_ALLOCATED);
        }
        Err(_) => assert!(!may && word(meta) == before),
    }
    assert!(meta.leaf_refs() == refs);
}

/// A return succeeds exactly for an allocated frame of its own, at the
/// generation given, with no mapping, and leaves it free. A return that is
/// refused changes nothing.
#[kani::proof]
#[kani::unwind(2)]
fn a_returned_frame_was_allocated_and_unmapped() {
    let (map, meta) = any_frame();
    let (before, refs) = (word(meta), meta.leaf_refs());
    let single = meta.flags() & TAIL == 0 && meta.order() == 0;
    let generation: u32 = kani::any();
    let outcome = map.retire(FRAME, generation);
    let may = before & STATE_MASK == ST_ALLOCATED && before >> 2 == generation && refs == 0 && single;
    assert!((outcome == ReturnOutcome::Returned) == may);
    assert!(word(meta) == if may { generation << 2 | ST_FREE } else { before });
    assert!(meta.leaf_refs() == refs);
}

/// A return moves the frame to free, looks at the mapping count again, whatever
/// that is by then, and either is done or puts the frame's word back.
#[kani::proof]
#[kani::unwind(2)]
fn a_return_that_finds_a_mapping_puts_the_frame_back() {
    let (map, meta) = any_frame();
    let before = word(meta);
    let Ok(step) = map.free_begin(FRAME, kani::any()) else {
        assert!(word(meta) == before);
        return;
    };
    let free = before & !STATE_MASK | ST_FREE;
    assert!(before & STATE_MASK == ST_ALLOCATED && word(meta) == free);
    let refs = kani::any();
    meta.leaf_refs.store(refs, Ordering::Relaxed);
    let outcome = map.free_finish(step);
    assert!((outcome == ReturnOutcome::Returned) == (refs == 0));
    assert!(word(meta) == if refs == 0 { free } else { before });
    assert!(meta.leaf_refs() == refs);
}

/// Nothing takes the external mark off a frame, whatever its other words are,
/// and a block with such a frame is not returned. The two proofs of a claim and
/// a return above cover a frame of its own, since the mark is a count above 0.
#[kani::proof]
#[kani::unwind(2)]
fn an_external_mark_stays() {
    let (map, meta) = any_frame();
    meta.leaf_refs.store(LEAF_EXTERNAL, Ordering::Relaxed);
    let before = word(meta);
    match kani::any::<u8>() {
        0 => assert!(map.check_block(BlockLease { pfn: FRAME, order: 0, generation: kani::any() }).is_err()),
        1 => assert!(map.decref_leaf(FRAME) != Decref::Last),
        2 => assert!(map.acquire_leaf(FRAME) != Ok(LeafMappingClass::Owned)),
        _ => assert!(map.mark_external(FRAME) != Ok(false) || before & STATE_MASK == ST_UNTRACKED),
    }
    assert!(meta.leaf_refs() == LEAF_EXTERNAL && word(meta) == before);
}
