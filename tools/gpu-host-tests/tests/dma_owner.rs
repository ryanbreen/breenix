//! R240 boot 20261211T223450Z-metal: the gpu suite read 438 pages short, and
//! the kernel heap's live bytes stayed 1,732,216 lower from the
//! coverage-spans-corpus case on (GT710_CASE_HEAP), with one more vmap block of
//! 1,310,720 bytes. The DMA ownership registry grows a slot per live allocation
//! and kept its room at the most ever live; op 6 now gives the room of its
//! empty chunks back (`dma_owner::release_spare`).
#![allow(dead_code)] // The census half of dma_owner.rs is not called here.
extern crate alloc;

#[path = "../../../kernel/src/gpu/dma_owner.rs"]
mod dma_owner;
include!("support/dma_owner_env.rs");

#[test]
fn op_6_gives_back_the_registry_room_past_its_live_records() {
    // The case's allocations, more than 16,384 live at once, as many spans draws hold.
    const CASE: usize = 16_385;
    let lasting = dma_owner::Allocation::new(1, "bring-up").unwrap();
    assert!(dma_owner::release_spare());
    let before = held();
    let case: Vec<_> = (0..CASE).map(|_| dma_owner::Allocation::new(1, "Pages").unwrap()).collect();
    drop(case);
    let kept = held() - before;
    // The case's 40-byte records keep their room after the drops, until op 6.
    assert!(kept >= CASE as isize * 40, "the registry kept {kept} bytes after its records were freed");
    assert!(dma_owner::release_spare());
    let left = held() - before;
    assert!(left <= 0, "the registry holds {left} bytes past its live records after op 6");
    // The record still live keeps its slot, and a drop after the release takes no heap block.
    let mut again = Vec::with_capacity(4);
    again.extend((0..4).map(|_| dma_owner::Allocation::new(1, "Pages").unwrap()));
    let grown = held();
    while let Some(allocation) = again.pop() {
        drop(allocation);
    }
    drop(lasting);
    assert_eq!(held(), grown, "a drop allocated or freed registry storage");
    assert!(dma_owner::release_spare());
}
