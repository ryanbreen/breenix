//! R240 boot 20261212T010129Z-metal: with op 6 giving back the DMA owner
//! registry's room past its last live record, the gpu suite still read 304
//! pages short, and the heap's live bytes after the suite stayed about 1 MB
//! higher. A record taken after the coverage-spans-corpus case freed its
//! allocations got a slot the case had used, near the top of the registry, and
//! the room up to that slot stayed.
#![allow(dead_code)] // The census half of dma_owner.rs is not called here.
extern crate alloc;

#[path = "../../../kernel/src/gpu/dma_owner.rs"]
mod dma_owner;
include!("support/dma_owner_env.rs");

/// A few pages at most: the suite's whole allowance is 48 counted pages.
const ROOM_FOR_A_LASTING_RECORD: isize = 4 * 4096;

#[test]
fn a_record_that_outlives_the_case_keeps_little_room_after_op_6() {
    const CASE: usize = 16_385;
    assert!(dma_owner::release_spare());
    let before = held();
    let case: Vec<_> = (0..CASE).map(|_| dma_owner::Allocation::new(1, "Pages").unwrap()).collect();
    drop(case);
    // Taken after the case, live through the reading.
    let lasting = dma_owner::Allocation::new(1, "GR-channel").unwrap();
    assert!(dma_owner::release_spare());
    let left = held() - before;
    assert!(left <= ROOM_FOR_A_LASTING_RECORD,
        "the registry holds {left} bytes for one live record after op 6");
    // The record still reads and drops, and op 6 then gives back what it kept.
    lasting.identify("GR-channel", 0, 1);
    drop(lasting);
    assert!(dma_owner::release_spare());
    assert!(held() - before <= 0, "the registry kept {} bytes with no live record", held() - before);
}
