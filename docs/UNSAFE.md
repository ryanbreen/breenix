# What the frame allocator's unsafe code relies on

This page is about one part of the kernel: the code that hands out physical
frames and takes them back, on ARM64 and x86-64. The `SAFETY` comment at each use
of `unsafe` there says why that use is sound. This page has what those comments
take for granted, and how good the evidence for it is. It does not say that the
code is safe.

## What is covered

In `kernel/src/memory/`:

- `boot_ranges.rs` and `boot_ranges_arm64.rs`, which turn the firmware's map of
  memory into a set of free ranges, with the part of `platform_config.rs` that asks
  the ARM64 processor where an address goes (`LiveBootMemory`).
- `frame_meta.rs`, the 64 bytes that the kernel keeps about each frame.
- `buddy.rs`, `zone.rs`, and `page_cache_cpu.rs`, the free lists. They have no
  unsafe code, but the unsafe code elsewhere depends on their being right.
- `frame_allocator.rs` and `dma.rs`, which hand out frames, runs of frames, and
  buffers for devices.

The rest of the kernel is not covered. That includes the page tables, the heap,
and the drivers, some of which the allocator depends on.

## What it relies on

**From outside the kernel**

- Memory that the firmware or the loader reports as free is RAM, and nothing but
  this kernel uses it. (UEFI 2.10, section 7.2; Devicetree Specification 0.4,
  sections 3.4 and 3.5; `MemoryRegionKind::Usable` in `bootloader_api`.)
- A write to the direct map's address for a page reaches that page and no other.
  On ARM64 the kernel asks the processor for each page that it uses at boot (`AT
  S1E1W`). A hypervisor's own tables are not in the answer. On x86-64 the loader
  makes the map, and its documentation does not say that the map is writable. The
  kernel has always depended on it.
- When two processors each write a word of their own and then read the other's,
  all `SeqCst`, at least one of them sees the other's write or a later one.

**From the kernel**

1. The boot range set gives out each page once, and never one that it keeps itself
   in. The free ranges hold nothing that the kernel uses at boot.
2. The buddy gives out each free frame once, until it gets it back.
3. A claimed frame is not claimed again before it is returned.
4. A frame is not given back while a page table is counted as mapping it, or, if it
   is marked external, ever. The clock's page is the only one marked.
5. Whoever returns a frame owns it, returns it once, and has first taken it out of
   every page table, translation cache, and device.
6. No device uses a `DmaBuffer` after its `free`.
7. A frame's list words, flags, and order have one writer at a time: the holder of
   the zone's or the page cache's lock while the frame is on that list, and its
   owner while it is allocated.
8. The direct map keeps every frame of the allocator mapped and writable.

## What is proved

[Kani](https://model-checking.github.io/kani/) looks at every value within the
bounds given here. The proofs are in `tools/frame-proofs`, and run over the kernel's
own files.

- A carve from a boot set of two ranges takes out exactly what it gives. Rounding a
  range keeps only whole pages.
- A block that the buddy cuts from a range is aligned and inside it, and the order
  for a run is the smallest that holds it.
- One claim, or one return, of one frame, with nothing else at work: it succeeds
  exactly when it may, and changes nothing when it is refused. That includes a
  return that finds a new mapping between its two steps.
- Nothing takes the external mark off a frame.

## What is tested

- Every short sequence of operations on a buddy of 8 frames: no frame has two owners,
  and none is lost.
- Every map of three ranges within six pages: the boot set gives each page once.
- A long random run over two zones and two page caches.
- A return that races a mapping, in every order of their steps, each step whole.

These are in `buddy_zones.rs` and `uefi_handoff.rs` in `tools/kmem-host-tests/tests`.

## What is only argued

- **That callers return only what is theirs (5).** `deallocate_frame` takes the
  number of a frame. A second return is refused while the frame is free. Once the
  frame has a new owner, the same second return takes it away from that owner, and
  nothing notices. We read the callers and found none that does it. The next change
  to one of them can end that.
- **That devices have stopped (6).** Nothing in the types keeps a device from writing
  to a buffer that was freed. We read each path that frees one.
- **Single loads and stores.** The tests run whole steps of a return and a mapping.
  Two claims at once, or other orders inside a step, are argued from the
  `compare_exchange` and the `SeqCst` order.
- **A return at work (3).** Between its two steps the frame reads as free, though the
  return can still be refused. A claim would succeed then. Only a frame that was just
  taken off a free list is claimed, and this one is on none.
- **One writer at a time (7), what the kernel uses at boot (1), the direct map (8),
  and everything from outside the kernel.**
- **Interrupts.** The zone and page cache locks are taken with interrupts masked. No
  test here runs an interrupt.
- **After 2^30 claims** of one frame its generation repeats, and a lease that was kept
  since then would be accepted again.

## Running the proofs and the tests

Kani is a tool to install, not a dependency. All the proofs together take a few
minutes:

```
cd tools/frame-proofs
cargo kani
```

`cargo kani --harness NAME` runs one. The tests are ordinary ones:

```
cargo test --manifest-path tools/kmem-host-tests/Cargo.toml --test buddy_zones --test uefi_handoff
```

Miri runs the code that goes through raw pointers, on a simulated memory:

```
cd tools/kmem-host-tests
MIRIFLAGS=-Zmiri-ignore-leaks cargo miri test --target aarch64-unknown-linux-gnu --test uefi_handoff -- fragmented_x86 fdt_uses_all
MIRIFLAGS=-Zmiri-ignore-leaks cargo miri test --target aarch64-unknown-linux-gnu --test buddy_zones -- a_split_block
```
