// Run kernel/src/syscall/mmap_placement.rs, the kernel's mmap address selection,
// over a VMA list whose endpoint reads are counted.
extern crate alloc;

mod memory {
    pub mod vma {
        pub const MMAP_REGION_START: u64 = 0x7000_0000_0000;
        pub const MMAP_REGION_END: u64 = MMAP_REGION_START + 0x4000_0000;

        pub struct Addr(pub u64);
        impl Addr {
            pub fn as_u64(&self) -> u64 {
                crate::READS.with(|reads| reads.set(reads.get() + 1));
                self.0
            }
        }

        pub struct Vma { pub start: Addr, pub end: Addr }

        /// The address space's VMA index, as a sorted list.
        #[derive(Default)]
        pub struct Vmas(pub Vec<Vma>);
        impl Vmas {
            pub fn len(&self) -> usize { self.0.len() }
            pub fn iter(&self) -> impl Iterator<Item = &Vma> { self.0.iter() }
            pub fn overlapping(&self, start: u64, end: u64) -> impl Iterator<Item = &Vma> {
                self.0.iter().filter(move |vma| vma.start.as_u64() < end && start < vma.end.as_u64())
            }
        }
    }

    // The address space's mapping metadata (E2.8), as the placement
    // functions reach it through the held mapping lock.
    pub mod address_space {
        use crate::memory::vma::Vmas;

        #[derive(Default)]
        pub struct Mapping {
            pub vmas: Vmas,
            pub bottom_up: bool,
            pub mmap_hint: u64,
            pub mmap_pending: Vec<(u64, u64)>,
            pub mmap_gaps: Option<crate::syscall::memory_common::MmapGaps>,
        }

        pub struct SpaceMut<'a> {
            pub mapping: Box<Mapping>,
            pub held: core::marker::PhantomData<&'a ()>,
        }
    }
}

mod syscall {
    pub mod memory_common {
        pub const PAGE_SIZE: u64 = 4096;
        pub fn round_down_to_page(addr: u64) -> u64 { addr & !(PAGE_SIZE - 1) }
        #[path = "@ROOT@/kernel/src/syscall/mmap_placement.rs"]
        mod mmap_placement;
        pub(crate) use mmap_placement::MmapGaps;
        pub use mmap_placement::{place_below_hint, placement_pending, release_placement};
    }
}

use memory::vma::{Addr, Vma, Vmas, MMAP_REGION_END as TOP, MMAP_REGION_START as FLOOR};
use memory::address_space::{Mapping, SpaceMut};
use syscall::memory_common::{place_below_hint, placement_pending, release_placement, PAGE_SIZE as P};

thread_local! { static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn process_with(ranges: impl IntoIterator<Item = (u64, u64)>) -> SpaceMut<'static> {
    SpaceMut {
        mapping: Box::new(Mapping {
            mmap_hint: TOP,
            vmas: Vmas(ranges.into_iter().map(|(start, end)| Vma { start: Addr(start), end: Addr(end) }).collect()),
            ..Mapping::default()
        }),
        held: core::marker::PhantomData,
    }
}

fn reads_after_reserving(count: u64, stride: u64) -> usize {
    // Highest addresses are occupied. In the fragmented fixture the holes
    // among the VMAs are also too small for the request.
    let mut process = process_with((0..count).rev().map(|index| {
        let end = TOP - index * stride * P;
        (end - P, end)
    }));
    let top = TOP - ((count - 1) * stride + 1) * P;
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(top - 2 * P));
    READS.with(|reads| reads.set(0));
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(top - 4 * P));
    READS.with(|reads| reads.get())
}

#[test]
fn placement_does_not_rescan_live_vmas() {
    let observed = [
        (reads_after_reserving(64, 1), reads_after_reserving(4096, 1)),
        (reads_after_reserving(64, 2), reads_after_reserving(4096, 2)),
    ];
    assert!(observed.iter().all(|&(small, large)| large <= small + 32),
        "VMA endpoint reads for 64 and 4096 live VMAs (dense, fragmented): {observed:?}");
}

#[test]
fn compat_layout_takes_the_lowest_gap() {
    let mut process = process_with([(FLOOR, FLOOR + P), (FLOOR + 2 * P, FLOOR + 4 * P)]);
    process.mapping.bottom_up = true;
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(FLOOR + 4 * P));
    assert_eq!(place_below_hint(&mut process, P), Some(FLOOR + P));
}

#[test]
fn highest_fit_respects_pending_ranges_alignment_and_floor() {
    let mut process = process_with([(TOP - 4 * P, TOP - 2 * P), (FLOOR + 2 * P, TOP - 6 * P)]);
    process.mapping.mmap_hint = FLOOR;
    assert_eq!(place_below_hint(&mut process, P + 1), Some(TOP - 2 * P));
    assert_eq!(process.mapping.mmap_hint, FLOOR);
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(TOP - 6 * P));
    assert!(placement_pending(&process, TOP - 6 * P, TOP - 5 * P));
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(FLOOR));
    assert_eq!(place_below_hint(&mut process, P), None);
    release_placement(&mut process, TOP - 2 * P, TOP - P);
    assert!(!placement_pending(&process, TOP - 2 * P, TOP));
    assert_eq!(place_below_hint(&mut process, 2 * P), Some(TOP - 2 * P));
}
