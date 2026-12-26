# What the frame allocator's unsafe code rests on

This page covers one part of the kernel: the code that hands out physical
frames and takes them back, on ARM64 and x86-64. It says nothing about the rest
of the kernel, which has about 1,900 uses of `unsafe` on ARM64 and 1,600 on
x86-64 and no page like this one.

Rust checks safe code. In `unsafe` code we ask to be believed. So each use of
`unsafe` here names the numbered claims it rests on, and this page has the
claims. A claim is one sentence that somebody could show to be false. Beside it
stands how strong its backing is. Nothing here says that the code is safe.

## What is covered

| Files in `kernel/src/` | What they do |
|---|---|
| `memory/boot_ranges.rs`, `memory/boot_ranges_arm64.rs` | Turn the firmware's map of memory into a set of free ranges |
| `platform_config.rs`, only `LiveBootMemory` | Asks the ARM64 processor where an address goes, before those files use it. What it does for the boot page tables is not covered |
| `memory/frame_meta.rs` | The 64 bytes that the kernel keeps about each frame |
| `memory/buddy.rs`, `memory/zone.rs`, `memory/page_cache_cpu.rs` | The free lists. They have no unsafe code, and the claims about them carry the most weight |
| `memory/frame_tally.rs`, `memory/frame_tally_core.rs` | The tests' count of frames that were kept. They have no unsafe code |
| `memory/frame_allocator.rs`, `memory/dma.rs` | Hand out frames, runs of frames, and buffers for devices, and take them back |

Page tables, the heap, and the drivers are not covered. Where the allocator
depends on them, a claim says so, and names each file that could break it.

## How to read a claim

- **A** is an axiom: about the firmware, the processor, or the language. Each
  processor has its own document and its own backing.
- **I** is an invariant: something our own code has to keep true. `owner` is the
  module that keeps it, and `breakers` are the functions that could break it,
  safe ones included. When the owner is "callers of" some functions, no module
  can keep it alone: `breakers` are then all the files that call them.
- `rests` names other claims that must hold for this one to hold.
- `backed` is `proved` (a tool looked at every case within the bounds given),
  `tested` (the test runs, for the cases it has), or `argued` (somebody thought
  about it). Most of the weight is on arguments.

In the code, `// SAFETY: [A1 I2] words` names the claims, and the words are what
the lines around it show. `[local]` needs no claim. `[caller]` passes the duty to
the caller of an `unsafe fn`.

`tests/teardown_structure.rs` checks the bookkeeping: each use has tags, each
number exists and is used, each axiom answers for both processors, each function,
test, and proof named here exists, and the files that call the functions of a
"callers of" claim are the files listed. So a new file that returns frames has to
be added here, by somebody who has looked at it. That is all the check does. It
cannot tell whether a claim is true.

## The claims

```toml
[A1]
say = "Memory that the firmware or the loader reports as free is RAM, and nothing but this kernel uses it."
on.x86_64 = { from = "bootloader_api, MemoryRegionKind::Usable: unused conventional memory, can be used by the kernel", backed = ["argued"] }
on.aarch64 = { from = "UEFI 2.10, 7.2, memory types after ExitBootServices (EfiConventionalMemory), and Devicetree Specification 0.4, 3.4 and 3.5 (/memory and /reserved-memory)", backed = ["argued"] }

[A2]
say = "A store to the address that `storage_page` gives for a page of free RAM reaches that page and no other."
on.x86_64 = { from = "bootloader_api, Mappings::physical_memory: maps the whole physical memory at an offset. It does not say writable", backed = ["argued"] }
on.aarch64 = { from = "Arm ARM DDI 0487, AT S1E1W and PAR_EL1: the output address and memory type for a write from EL1, or a fault. A hypervisor's second stage is not in the answer", backed = ["argued"] }

[A3]
say = "`FrameAllocator::allocate_frame` asks its implementation for frames that nothing uses, each given once, and for nothing more."
on.x86_64 = { from = "x86_64 0.15.4, structures::paging::FrameAllocator, Safety: returns only unique unused frames", backed = ["argued"] }
on.aarch64 = { from = "kernel/src/memory/arch_stub.rs, FrameAllocator, Safety (our own trait)", backed = ["argued"] }

[A4]
say = "When two processors each write a word of their own and then read the other's, all four SeqCst, at least one reads what the other wrote, or what a later write of that word left there."
on.x86_64 = { from = "core::sync::atomic, Ordering::SeqCst, and C++20 [atomics.order]: one total order of all SeqCst operations, in which a read gives the last write before it or a later one", backed = ["argued"] }
on.aarch64 = { from = "core::sync::atomic, Ordering::SeqCst, and C++20 [atomics.order]: one total order of all SeqCst operations, in which a read gives the last write before it or a later one", backed = ["argued"] }

[I1]
say = "A page that a boot builder took out of the range set, and that `restore_carved_page` has not put back, is in no range of the set and is not taken again."
owner = "boot_ranges.rs"
state = ["RangeSet"]
breakers = ["append_page", "grow", "insert", "insert_raw", "replace", "remove", "carve", "carve_mapped_page", "restore_carved_page", "retain_below", "release_pending", "build", "arm64_direct_map.rs::extend"]
backed = [
  "proved: Kani a_carve_takes_its_pages_out_of_the_set, any carve from any set of two ranges on one storage page",
  "proved: Kani a_rounded_range_holds_only_whole_pages, every range",
  "tested: uefi_handoff.rs::every_map_of_three_short_ranges_gives_each_page_once, every map of three ranges within six pages",
  "tested: uefi_handoff.rs::fragmented_x86_ranges_grow_and_carve_the_highest_aligned_fit, one set of two storage pages",
  "tested: uefi_handoff.rs::e1_2_tables_cover_only_ram_with_minimal_leaves_or_leave_the_low_pool, one direct map that runs short and puts back the 3 pages it took",
  "argued: longer sets, and that only `extend` puts pages back, before any of them is a table, so no page that a use of unsafe keeps is among them",
]

[I2]
say = "Two blocks that a `Buddy` gave out and has not got back never share a frame, and neither shares one with a block on its lists."
owner = "buddy.rs"
state = ["Buddy"]
breakers = ["seed", "link", "unlink", "split", "split_for", "maybe_retag", "alloc", "take", "take_run", "take_frame", "free", "free_range", "frame_allocator.rs::seed_zones", "frame_allocator.rs::allocate_run", "frame_allocator.rs::alloc_pages", "frame_allocator.rs::return_block", "zone.rs::free", "zone.rs::free_range", "page_cache_cpu.rs::free", "page_cache_cpu.rs::free_to_zone", "page_cache_cpu.rs::give_back"]
rests = ["I3", "I8"]
backed = [
  "tested: buddy_zones.rs::every_short_sequence_gives_each_frame_one_owner, every sequence of 3 operations with 2 classes and of 4 allocations or frees, on every range within 8 frames",
  "tested: buddy_zones.rs::invariants_hold_after_each_of_100000_operations_seed_e1080010, one random sequence over 1,024 frames, two zones, and two page caches",
  "proved: Kani a_block_cut_from_a_range_is_aligned_and_inside, every range that is not empty",
  "proved: Kani the_order_of_a_run_is_the_smallest_that_holds_it, every length but 0, which `take_run` refuses first",
  "argued: blocks of 2 MiB and more in every order, and that each caller returns the block it got",
]

[I3]
say = "A claimed frame is not claimed again until a return of it has succeeded, and its state is Allocated in between, except while a return is at work: that sets it to Free, and sets it back when it is refused."
owner = "frame_meta.rs"
state = ["FrameMeta::state_gen"]
breakers = ["claim", "claim_block", "free_begin", "free_finish", "retire", "transition_block", "split_block", "build", "frame_allocator.rs::allocate_claimed", "frame_allocator.rs::allocate_frames_ahead", "frame_allocator.rs::allocate_run", "frame_allocator.rs::alloc_pages", "frame_allocator_tests.rs::stale_lease_fixture"]
rests = ["I5"]
backed = [
  "proved: Kani a_claimed_frame_was_free_and_unmapped, one claim alone, from every value of the state and the mapping count",
  "proved: Kani a_returned_frame_was_allocated_and_unmapped, one return alone, from every value of the state, the count, the flags, and the order",
  "proved: Kani a_return_that_finds_a_mapping_puts_the_frame_back, one return alone, from every value of the state and the count, and every count that it finds after the first step",
  "argued: two claims at once, where one compare_exchange wins",
  "argued: a claim while a return is at work, which the state would allow. The five callers claim only frames that they just took off a free list, and such a frame is on none",
]

[I4]
say = "A frame is not given back while its count of page table mappings is above 0."
owner = "frame_meta.rs"
state = ["FrameMeta::leaf_refs", "FrameMeta::state_gen"]
breakers = ["free_begin", "free_finish", "leaf_observe", "leaf_count", "leaf_confirm", "acquire_leaf", "decref_leaf", "mark_external", "claim"]
rests = ["A4"]
backed = [
  "tested: buddy_zones.rs::a_mapping_racing_a_frame_return_has_one_winner_in_10_orders, every order of whole steps",
  "tested: buddy_zones.rs::a_mapping_racing_a_block_return_has_one_winner, two orders",
  "tested: buddy_zones.rs::a_delayed_acquire_does_not_attach_to_the_next_allocation, one order",
  "argued: the orders of the single loads and stores inside a step, the later writes that A4 allows, and that every process mapping is counted before it is in a table",
]

[I5]
say = "Whoever returns a frame has it, returns it once, and has first taken it out of every page table, translation cache, and device."
owner = "callers of deallocate_frame, deallocate_leaf_frame, deallocate_slab_frame, return_lease"
breakers = [
  "arch_impl/aarch64/elf.rs",
  "arch_impl/x86_64/timer.rs",
  "block/memory_device.rs",
  "drivers/e1000/mod.rs",
  "drivers/virtio/net_legacy.rs",
  "drivers/virtio/queue.rs",
  "drivers/xhci/mod.rs",
  "elf.rs",
  "fs/vfs/path_cache_page.rs",
  "gpu/dma.rs",
  "gpu/gk208/system_dma.rs",
  "interrupts.rs",
  "ipc/shmem/object.rs",
  "memory/anon_map.rs",
  "memory/dma.rs",
  "memory/file_map.rs",
  "memory/frame_allocator.rs",
  "memory/frame_allocator_tests.rs",
  "memory/frame_metadata.rs",
  "memory/kernel_page_table.rs",
  "memory/kernel_stack.rs",
  "memory/kmem.rs",
  "memory/kva.rs",
  "memory/large.rs",
  "memory/process_memory.rs",
  "memory/stack.rs",
  "memory/swap/paging.rs",
  "process/limits.rs",
  "process/manager.rs",
  "syscall/graphics.rs",
  "syscall/memory.rs",
  "syscall/memory_advice.rs",
  "syscall/memory_common.rs",
  "task/process_task.rs",
  "test_framework/registry.rs",
  "time/user_clock.rs",
  "tracing/providers/teardown.rs",
]
rests = ["I4", "I6", "I9"]
backed = ["argued"]

[I6]
say = "No device reads or writes a `DmaBuffer` after its `free`."
owner = "callers of dma::alloc, DmaBuffer"
breakers = [
  "drivers/ahci/mod.rs",
  "drivers/bcm5720/mod.rs",
  "drivers/e1000/mod.rs",
  "drivers/nvme/mod.rs",
  "drivers/rtl8139.rs",
  "drivers/virtio/block.rs",
  "drivers/virtio/block_mmio.rs",
  "drivers/virtio/net_legacy.rs",
  "drivers/virtio/net_mmio.rs",
  "drivers/virtio/queue.rs",
  "drivers/xhci/mod.rs",
  "gpu/dma.rs",
  "memory/dma.rs",
  "net/packet.rs",
]
backed = ["argued"]

[I7]
say = "While the kernel reads the loader's copy of the firmware's map, no page of that copy is used for the range set."
owner = "boot_ranges_arm64.rs"
state = ["the map buffer that `HardwareConfig` names"]
breakers = ["from_hardware_config", "sweep", "boot_ranges.rs::grow", "boot_ranges.rs::build"]
backed = [
  "tested: uefi_handoff.rs::buffer_release_excludes_fixed_runtime_overlapping_and_unrelated_pages, five maps",
  "tested: uefi_handoff.rs::validates_metadata_mapping_and_ownership_before_consuming_descriptors, the refusals",
  "argued: other maps, since a pending range is never used for storage",
]

[I8]
say = "A frame's list words, flags, and order have one writer at a time: the holder of the zone's lock or the page cache's lock while the frame is on that list, and its owner while it is allocated."
owner = "callers of set_link_next, set_link_prev, clear_links, set_slab, set_vmap_record, set_cache"
breakers = [
  "memory/buddy.rs",
  "memory/file_map.rs",
  "memory/frame_meta.rs",
  "memory/kmem.rs",
  "memory/large.rs",
  "memory/page_cache_cpu.rs",
  "memory/slab_cache.rs",
]
backed = ["argued"]

[I9]
say = "A frame that is marked external is never given back."
owner = "frame_meta.rs"
state = ["FrameMeta::leaf_refs"]
breakers = ["mark_external", "claim", "free_begin", "free_finish", "check_block", "transition_block", "leaf_count", "leaf_confirm", "decref_leaf", "build"]
backed = [
  "proved: Kani a_returned_frame_was_allocated_and_unmapped, one return alone, from every value of the state, the count, the flags, and the order",
  "proved: Kani an_external_mark_stays, each other operation alone on one frame, from every value of its other words",
  "tested: buddy_zones.rs::a_delayed_acquire_does_not_attach_to_the_next_allocation, one mapping that comes late",
  "argued: operations at once. `leaf_confirm` takes off only what `leaf_count` added, and a frame with a count refuses the mark",
]

[I10]
say = "The ranges given to the boot builders hold no page of the kernel's image, its boot stacks, its boot page tables, or the device tree."
owner = "platform_config.rs"
state = ["KERNEL_FIXED_RANGES"]
breakers = ["kernel_fixed_ranges", "frame_pool_from_qemu_dtb", "init_from_parallels", "boot_ranges_arm64.rs::from_fdt", "boot_ranges_arm64.rs::from_hardware_config", "boot_ranges_arm64.rs::sweep", "frame_allocator.rs::init"]
rests = ["A1"]
backed = ["argued"]

[I11]
say = "Every frame given to the buddy stays mapped, writable, at its address in the direct map until the kernel stops."
owner = "arm64_direct_map.rs"
state = ["the kernel's page tables for the direct map"]
breakers = ["extend", "boot_ranges.rs::retain_below", "kernel_page_table.rs::build_master_kernel_pml4", "kernel_page_table.rs::map_kernel_page", "kernel_page_table.rs::unmap_kernel_page"]
rests = ["A2"]
backed = [
  "tested: uefi_handoff.rs::e1_2_tables_cover_only_ram_with_minimal_leaves_or_leave_the_low_pool, on ARM64, in simulated tables",
  "argued: that no later change of the tables takes the direct map away",
]
```

## What holds up least

**Returning a frame that is not yours (I5).** `deallocate_frame` takes the number
of a frame. It asks the frame's metadata for the present generation and returns
the frame at that generation. A second return is refused while the frame is
free. Once the frame has a new owner, the same second return takes it away from
that owner, and nothing notices. A `FrameLease`, which carries the generation of
the claim, would be refused. Nearly all callers have only the number. We read
each of them and found none that returns a frame twice. That is an argument, and
the next change to one of those files can end it.

**Devices (I6).** Nothing in the types keeps a device from writing to a buffer
that was freed. The drivers keep the frames for good when they cannot tell that
the device has stopped. We read each path that does free one.

**Mappings that are not counted (I9).** The page with the clock is marked
external, and the allocator cannot see which tables map it. To wait until none
does would not be enough: a processor could have been allowed to map the frame and
not have done it yet. So nothing takes the mark away. A frame marked by mistake is
lost, and is not given to somebody else. The clock's frame is the only one marked
today.

**A return at work (I3).** Between its two steps a return has set the frame to
Free, and it may still be refused. In that time the state would let anybody claim
the frame. What prevents it is that only frames from a free list are claimed. A
mapping that is dropped in that time is not counted down, and the frame is lost.

**The race of a return with a mapping (I4).** The tests run the steps of the two
in every order, each step whole. The step that ends a return is a loop of loads
and exchanges, and no test stops between those. A4 also lets one side read a later
value than the one that the other wrote. A later state is Free again, or Allocated
from the same return, which then reads the count once more, or a later claim's,
with another generation. A later count has the other mappings in it, and each of
them takes off only what it added.

**Interrupts.** The zone locks and the page caches' locks are taken with
interrupts masked, and a handler that needs a frame waits for no lock that its
own processor holds. No test here runs an interrupt.

**After 2^30 claims.** A frame's generation has 30 bits. A lease that was kept
while its frame was claimed 2^30 more times would be accepted again.

**x86-64's map of physical memory (A2).** Its documentation does not say that the
map is writable. The kernel has always depended on it.

## Running the proofs and the tests

The proofs need [Kani](https://model-checking.github.io/kani/), which is a tool
and not a dependency. They run over the kernel's own files, from
`tools/frame-proofs`. The slowest takes about half a minute. We planted a fault
for each proof and each of the two exhaustive tests, and each was found.

```
cd tools/frame-proofs
cargo kani
```

The tests are ordinary ones:

```
cargo test --manifest-path tools/kmem-host-tests/Cargo.toml --test buddy_zones --test uefi_handoff
```

Miri runs the parts that go through raw pointers, on a simulated memory:

```
cd tools/kmem-host-tests
MIRIFLAGS=-Zmiri-ignore-leaks cargo miri test --target aarch64-unknown-linux-gnu --test uefi_handoff -- fragmented_x86 fdt_uses_all
MIRIFLAGS=-Zmiri-ignore-leaks cargo miri test --target aarch64-unknown-linux-gnu --test buddy_zones -- a_split_block
```
