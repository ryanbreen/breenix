//! E1-10: kernel stacks from the buddy (E1 plan 6.5 and 11), driven through
//! the kernel's own `kstack_core.rs` over E1-5's stack window
//! (`kva_window.rs`, `kva_extent.rs`, `kva_map.rs`) and x86's kernel-unmap
//! flush (`tlb_request.rs`), with simulated page tables, buddy blocks and
//! per-CPU TLBs.
//!
//! The CPUs are simulated under a fixed schedule: no threads, no timing.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_extent.rs"]
mod kva_extent;
// The ARM64 encoding and the kernel's thresholds and names are not used here.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_map.rs"]
mod kva_map;
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/kva_window.rs"]
mod kva_window;
#[path = "../../../kernel/src/memory/kstack_core.rs"]
mod kstack_core;
// The kernel's shootdown uses the request kinds this file does not.
#[allow(dead_code)]
#[path = "../../../kernel/src/memory/tlb_request.rs"]
mod tlb_request;

use kstack_core::{Geometry, Space, Stack, StackError};
use kva_extent::Allocation;
use kva_map::{Format, MapError, TableMemory, TablePages, Walk, X86};
use kva_window::{Placement, Window, WindowId};

const PAGE: u64 = 4096;
const MIB: u64 = 1 << 20;
/// ARM64's and x86 production's stacks, 128 KiB each.
const ARM64_STACKS: Geometry = Geometry::new(128 << 10);
const X86_STACKS: Geometry = Geometry::new(128 << 10);
/// Frames are addresses from here up; only table pages have bytes.
const FRAME_BASE: u64 = 1 << 32;

#[repr(C, align(4096))]
struct Page([AtomicU64; 512]);

/// Table pages, addressed by physical address. Page 0 is not handed out.
struct Tables {
    pages: Box<[Page]>,
    next: Cell<usize>,
}

impl Tables {
    fn new(pages: usize) -> Self {
        let pages = (0..pages).map(|_| Page([const { AtomicU64::new(0) }; 512])).collect();
        Tables { pages, next: Cell::new(1) }
    }

    fn page(&self) -> Option<u64> {
        let index = self.next.get();
        (index < self.pages.len()).then(|| {
            self.next.set(index + 1);
            index as u64 * PAGE
        })
    }
}

impl TableMemory for Tables {
    fn load(&self, table: u64, index: usize) -> u64 {
        self.pages[(table / PAGE) as usize].0[index].load(Ordering::Acquire)
    }
    fn store(&self, table: u64, index: usize, value: u64) {
        self.pages[(table / PAGE) as usize].0[index].store(value, Ordering::Release);
    }
    fn compare_exchange(&self, table: u64, index: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.pages[(table / PAGE) as usize].0[index].compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire)
    }
    fn zero(&self, page: u64) {
        for entry in self.pages[(page / PAGE) as usize].0.iter() {
            entry.store(0, Ordering::Relaxed);
        }
    }
    fn publish_table(&self) {}
}

struct TableSource<'a>(&'a Tables);

impl TablePages for TableSource<'_> {
    fn allocate(&mut self) -> Option<u64> {
        self.0.page()
    }
    fn free(&mut self, _page: u64) {}
}

/// One CPU's TLB, following Intel SDM vol. 3A §4.10.4.1 with CR4.PGE set:
/// window leaves are global, so only `invlpg` or a PGE toggle drops them.
#[derive(Default)]
struct FakeTlb {
    entries: HashMap<u64, u64>,
}

impl tlb_request::TlbOps for FakeTlb {
    fn invlpg(&mut self, va: u64) {
        self.entries.remove(&(va & !(PAGE - 1)));
    }
    fn reload_cr3(&mut self) {}
    fn toggle_global_pages(&mut self) {
        self.entries.clear();
    }
    fn release_root(&mut self, _root: u64) {}
}

/// The CPUs as the x86 kernel-unmap shootdown reaches them.
struct FixtureCpus<'a> {
    tlbs: &'a mut [FakeTlb],
}

impl FixtureCpus<'_> {
    fn run(tlb: &mut FakeTlb, request: tlb_request::Request) {
        let (kind, arg) = tlb_request::encode(request);
        // SAFETY: the page list a request names outlives the flush call.
        unsafe { tlb_request::execute(kind, arg, tlb) };
    }
}

impl tlb_request::Shootdown for FixtureCpus<'_> {
    fn here(&mut self, request: tlb_request::Request) {
        Self::run(&mut self.tlbs[0], request);
    }
    fn others(&mut self, request: tlb_request::Request) {
        for tlb in self.tlbs[1..].iter_mut() {
            Self::run(tlb, request);
        }
    }
}

/// A kernel half with the stack window for `ram` bytes of RAM open in PML4
/// slot 300, over x86 tables and 4 CPUs, and a buddy that hands out blocks
/// of consecutive frames until `ram` bytes of frames are taken.
struct World {
    tables: Tables,
    root: u64,
    window: Window,
    _nodes: Vec<u64>,
    tlbs: Vec<FakeTlb>,
    next_frame: u64,
    frames_left: u64,
    /// Whether the buddy has a free block of a stack's order. Without one its
    /// free frames lie in shorter runs, as when the page cache's frames are
    /// spread through memory (DEV-275(3)).
    block_free: bool,
    /// Frames given back after a flush.
    offered: Vec<u64>,
}

impl World {
    fn new(ram: u64) -> World {
        let tables = Tables::new(512);
        let root = tables.page().unwrap();
        let pdpt = tables.page().unwrap();
        let slot = 300;
        tables.store(root, slot, X86::table(pdpt));
        let id = WindowId::Stack;
        let placement = Placement { id, first_slot: slot, slots: 1, base: kva_window::slot_va(slot), bytes: id.bytes(ram) };
        let mut window = Window::new(placement, id.shape().0);
        let mut nodes = vec![0u64; 1 << 16];
        unsafe { window.extents.add_nodes(nodes.as_mut_ptr() as *mut u8, nodes.len() * 8) };
        window.open().unwrap();
        World {
            tables,
            root,
            window,
            _nodes: nodes,
            tlbs: (0..4).map(|_| FakeTlb::default()).collect(),
            next_frame: FRAME_BASE,
            frames_left: ram / PAGE,
            block_free: true,
            offered: Vec::new(),
        }
    }

    /// The frame `va` translates to through the tables, if any.
    fn translate(&self, va: u64) -> Option<u64> {
        let Walk::Table(table) = kva_map::walk::<X86, _>(&self.tables, self.root, va & !(PAGE - 1), 3) else {
            return None;
        };
        let leaf = self.tables.load(table, kva_map::index(va, 3));
        X86::is_valid(leaf).then(|| X86::address(leaf))
    }

    /// Each CPU reads each page of `stack`, caching its translation.
    fn touch(&mut self, stack: &Stack) {
        for page in (stack.bottom..stack.top).step_by(PAGE as usize) {
            let pa = self.translate(page).expect("a stack page is mapped");
            for tlb in self.tlbs.iter_mut() {
                tlb.entries.insert(page, pa);
            }
        }
    }

    /// Flush the window's pending unmaps with x86's kernel-unmap flush on
    /// each CPU, then give back their frames and VA. Returns the frames.
    fn flush(&mut self) -> usize {
        let batch = self.window.take_pending();
        let mut tlb = tlb_request::KernelUnmap(FixtureCpus { tlbs: &mut self.tlbs });
        let flushed = batch.flush::<X86, _, _>(&self.tables, self.root, &mut tlb);
        let mut frames = 0;
        let (tlbs, offered) = (&self.tlbs, &mut self.offered);
        flushed.reclaim::<X86, _>(&self.tables, self.root, |pa, bytes| {
            assert_eq!(bytes, PAGE);
            for (cpu, tlb) in tlbs.iter().enumerate() {
                assert!(!tlb.entries.values().any(|&cached| cached == pa), "CPU {cpu} still reaches frame {pa:#x} as it is offered back");
            }
            offered.push(pa);
            frames += 1;
        });
        self.window.release(flushed).unwrap();
        frames
    }
}

impl Space for World {
    type Error = &'static str;
    fn base(&self) -> u64 {
        self.window.placement.base
    }
    fn reserve_va(&mut self, len: u64) -> Result<Allocation, &'static str> {
        self.window.reserve(len, PAGE).map_err(|_| "no VA")
    }
    fn back(&mut self, allocation: &Allocation, pages: usize, order: u8) -> Result<(), &'static str> {
        assert_eq!(1 << order, pages, "a stack is one buddy block");
        if !self.block_free {
            return Err("no block");
        }
        if self.frames_left < pages as u64 {
            return Err("no frames");
        }
        let block = self.next_frame;
        match kva_map::map_range::<X86, _>(&self.tables, self.root, allocation.start, pages as u64 * PAGE, 3, |o| block + o, &mut TableSource(&self.tables)) {
            Ok(_) => {
                self.next_frame += pages as u64 * PAGE;
                self.frames_left -= pages as u64;
                Ok(())
            }
            Err(MapError::NoTables { .. }) => Err("no tables"),
            Err(error) => panic!("{error:?}"),
        }
    }
    /// Alternate frames from the next free one, so a stack's frames are not
    /// adjacent.
    fn back_frames(&mut self, allocation: &Allocation, pages: usize) -> Result<(), &'static str> {
        if self.frames_left < pages as u64 {
            return Err("no frames");
        }
        let first = self.next_frame;
        match kva_map::map_range::<X86, _>(&self.tables, self.root, allocation.start, pages as u64 * PAGE, 3, |o| first + 2 * o, &mut TableSource(&self.tables)) {
            Ok(_) => {
                self.next_frame += 2 * pages as u64 * PAGE;
                self.frames_left -= pages as u64;
                Ok(())
            }
            Err(MapError::NoTables { .. }) => Err("no tables"),
            Err(error) => panic!("{error:?}"),
        }
    }
    fn release(&mut self, allocation: Allocation) {
        self.window.unmap::<X86, _>(&self.tables, self.root, &allocation).unwrap();
    }
}

/// The kernel's stack allocator on the 512 MiB rig: one stack's slot per
/// call, or no slot when it refuses. Its stacks come from the stack window, sized from
/// RAM, and from frames.
fn rig_allocator() -> impl FnMut() -> Option<usize> {
    let mut world = World::new(512 * MIB);
    move || kstack_core::allocate(&mut world, ARM64_STACKS).ok().map(|stack| stack.slot)
}

/// The thread limit is memory, not a pool: 1,000 stacks (125 MiB of a 512 MiB
/// machine) are each given.
#[test]
fn a_thousand_kernel_stacks_fit_on_the_rig() {
    let mut allocate = rig_allocator();
    for n in 1..=1000 {
        assert!(allocate().is_some(), "the kernel refused stack {n} of 1000");
    }
}

/// What ends the stacks is the frames: with frames for exactly 40 stacks the
/// 41st is refused for frames, and the refusal leaves no VA reserved. Each
/// stack has its own slot, at the top `slot_top` names.
#[test]
fn memory_ends_the_stacks_and_a_refusal_keeps_no_va() {
    let mut world = World::new(40 * ARM64_STACKS.stack_bytes);
    let base = world.base();
    let mut slots = HashSet::new();
    for _ in 0..40 {
        let stack = kstack_core::allocate(&mut world, ARM64_STACKS).unwrap();
        assert!(slots.insert(stack.slot), "slot {} given twice", stack.slot);
        assert_eq!(stack.top, ARM64_STACKS.slot_top(base, stack.slot));
        assert_eq!(stack.top - stack.bottom, ARM64_STACKS.stack_bytes);
    }
    let free_before = world.window.extents.free_bytes();
    assert_eq!(kstack_core::allocate(&mut world, ARM64_STACKS), Err(StackError::Space("no frames")));
    assert_eq!(world.window.extents.free_bytes(), free_before, "a refused stack kept its VA");
}

/// Each stack's guard page is unmapped, and a freed stack's frames are
/// offered back only after the flush that leaves no CPU reaching them. Its
/// VA waits for that flush too; then a new stack takes its slot again.
#[test]
fn guard_pages_are_unmapped_and_a_freed_stack_waits_for_the_flush() {
    let mut world = World::new(512 * MIB);
    let base = world.base();
    let stacks: Vec<Stack> = (0..3).map(|_| kstack_core::allocate(&mut world, X86_STACKS).unwrap()).collect();
    for (index, stack) in stacks.iter().enumerate() {
        assert_eq!(world.translate(stack.bottom - PAGE), None, "stack {index}'s guard page is mapped");
        let frames: Vec<u64> = (stack.bottom..stack.top).step_by(PAGE as usize).map(|va| world.translate(va).unwrap()).collect();
        assert_eq!(frames.len(), X86_STACKS.pages());
        assert!(frames.windows(2).all(|pair| pair[1] == pair[0] + PAGE), "stack {index} is not one block");
        assert_eq!(stack.top, X86_STACKS.slot_top(base, stack.slot));
    }
    for stack in &stacks {
        world.touch(stack);
    }

    let freed = stacks[1];
    let freed_frames: HashSet<u64> = (freed.bottom..freed.top).step_by(PAGE as usize).map(|va| world.translate(va).unwrap()).collect();
    kstack_core::release(&mut world, freed);
    assert!((freed.bottom..freed.top).step_by(PAGE as usize).all(|va| world.translate(va).is_none()));
    assert!(world.offered.is_empty(), "a frame came back before the flush");
    let during = kstack_core::allocate(&mut world, X86_STACKS).unwrap();
    assert_ne!(during.slot, freed.slot, "the freed stack's VA was reused before the flush");

    assert_eq!(world.flush(), X86_STACKS.pages());
    assert_eq!(world.offered.iter().copied().collect::<HashSet<u64>>(), freed_frames);
    let after = kstack_core::allocate(&mut world, X86_STACKS).unwrap();
    assert_eq!(after.slot, freed.slot, "the flushed slot is the smallest free extent");
    assert_eq!(world.translate(after.bottom - PAGE), None);
}

/// A buddy whose free frames lie only in runs shorter than a stack's block
/// still gives a stack (DEV-275(3)): each of its pages maps to a frame of its
/// own, below the unmapped guard page, and each frame is offered back after
/// the flush. Red at 5e6b8cb7a, where a stack had to be one buddy block:
/// clone failed with 1.16 GB of 2 GB free in bbench run hl-seqmem-20261205-b.
#[test]
fn a_stack_is_given_when_no_block_of_its_order_is_free() {
    let mut world = World::new(512 * MIB);
    world.block_free = false;
    let stack = kstack_core::allocate(&mut world, ARM64_STACKS).expect("a stack with no block of its order free");
    assert_eq!(world.translate(stack.bottom - PAGE), None, "the guard page is mapped");
    let frames: HashSet<u64> = (stack.bottom..stack.top)
        .step_by(PAGE as usize)
        .map(|va| world.translate(va).expect("a stack page is mapped"))
        .collect();
    assert_eq!(frames.len(), ARM64_STACKS.pages(), "two of the stack's pages share a frame");
    world.touch(&stack);
    kstack_core::release(&mut world, stack);
    assert!(world.offered.is_empty(), "a frame came back before the flush");
    assert_eq!(world.flush(), ARM64_STACKS.pages());
    assert_eq!(world.offered.iter().copied().collect::<HashSet<u64>>(), frames);
}

/// A word is inside a stack only when its 8 bytes lie between the
/// stack's bottom and its top. A thread that has not run yet saves its
/// stack's top as its SP, and the word 0x20 above that SP is in the next
/// slot's guard page, which a diagnostic read must not touch.
#[test]
fn a_word_above_a_stack_top_is_outside_the_stack() {
    let top = ARM64_STACKS.slot_top(0x1000_0000, 16);
    let bottom = top - ARM64_STACKS.stack_bytes;
    assert!(!ARM64_STACKS.holds_word(top, top + 0x20), "0x20 above a saved top");
    assert!(!ARM64_STACKS.holds_word(top, top), "the word at the top");
    assert!(!ARM64_STACKS.holds_word(top, top - 4), "a word straddling the top");
    assert!(ARM64_STACKS.holds_word(top, top - 8), "the highest word");
    assert!(ARM64_STACKS.holds_word(top, top - 0x28 + 0x20), "0x20 above an interior SP");
    assert!(ARM64_STACKS.holds_word(top, bottom), "the lowest word");
    assert!(!ARM64_STACKS.holds_word(top, bottom - 8), "the guard page below");
    assert!(!ARM64_STACKS.holds_word(u64::MAX, u64::MAX - 4), "no overflow at the end of VA");
}
