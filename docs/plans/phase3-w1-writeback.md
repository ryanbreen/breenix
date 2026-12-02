# Phase 3 W1 writeback addendum

DEV-170(2), lane S. Source inspected at `71732f370`. Implementation is
blocked pending a ruling on the memory-side writeback contract.

## Why the current cache contract blocks direct DMA

[`GenFrame::copy_to`](../../kernel/src/memory/file_map.rs#L753) holds the
generation slot lock for a CPU copy. [`CacheWrite::give_copy`](../../kernel/src/memory/file_map.rs#L830)
can move the frozen slot to a different frame and let a later `write()` or
shrink edit the original cache frame. A request that already published the
original address still names that frame. Keeping the generation alive follows
the slot, and taking an extra allocator reference to the original frame only
keeps its storage allocated.

A writable shared mapping can also store through a PTE without taking the
BreenFS mount or generation slot lock. The fault path
[maps the cache frame](../../kernel/src/memory/file_map.rs#L6053) with writable
permissions for that binding. E3-8 recorded that a binding gained after a write
shared a frame can do this during the drain. The existing drain computes the
CRC and sends the same copied bytes. With direct DMA, a store between CRC
calculation and device consumption would let the device see different bytes.
See [E3-8 as built](e3-page-cache.md#L2889) and
[`DirtyPages::write_runs_shared`](../../kernel/src/fs/breenfs/dirty.rs#L200).

The deviation from S5 is a prerequisite. W1 needs an immutable pin on the
exact frame from before checksum calculation through verified DMA retirement.
The pin must participate in the memory-owned mutation and mapping paths.
That changes the page-cache contract across lanes and triggers the DEV-39(2)
stop. The proposed contract fits the existing BreenFS disk format.

DEV-123(1) holds the related E3-8b draft. Its description records the
late-binding case for a frame shared by `write()` as still open, so the
draft by itself does not supply W1's contract.
[E3-8b draft and scope](https://github.com/ryanbreen/breenix/pull/3396).

## Proposed design for the ruling

- Acquire an owned read-only pin on the generation frame. While pinned, later
  writes and EOF tail edits use a replacement live frame. Writable shared
  mappings must be write-protected with their stale writable translations
  retired before pin acquisition completes. A later mapped store must take
  the replacement-frame path, and existing mappings must follow the live
  replacement through the reverse map. The generation slot keeps the original
  frame available for preparation retries. Reclaim and truncation may drop
  other references while the pin keeps the DMA frame alive.
- Keep a pin in each request slot before publishing descriptors. Verified
  used-ring retirement, including a returned media error, ends that slot's
  DMA ownership. A retry holds its own pin before it publishes, with the
  same generation bytes kept available across the handoff. A timeout,
  queue stop or invalid used-ring entry with unaccounted-for requests
  retains their pins until reset proves quiescence. The current stopped
  queue keeps its DMA storage because it has no recovery path.
  See [`BlkQueue::stop`](../../kernel/src/drivers/virtio/blk_queue.rs#L632).
- Preserve the existing 256-block REF cap and partial-EOF padding and CRCs.
  Carry frame spans through preparation for eligible MMIO writes, and
  split at the transport's negotiated `seg_max` and `size_max` and its
  descriptor capacity. Coalesce physically adjacent spans within the size
  limit and advance the sector by the actual bytes submitted. Use the
  queue's free descriptor and request slot credits for the direct write
  window. Retain preallocated bounce storage for reads and slice callers.
  See [Virtio 1.2, sections 2.7 and 5.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html).
- Keep the cache admission and generation receipt boundaries. Drain every
  issued data chain before proceeding to the first flush, then write the
  superblocks, issue the second flush and install the generation. Retain the
  existing backend path for devices without the MMIO frame-write capability.
  See [`PreparedCommit::write_cached`](../../kernel/src/fs/breenfs/commit.rs#L515).

## Checks and measurement

Commit each host check on its own and record its red result before
implementation. Pause a fake device with a submitted frame and drive an
overwrite, truncation or eviction, then an error and retry. Assert the
frame identity and bytes throughout each in-flight interval, including a
store through a shared writable mapping. Drive a
fragmented write across a small device segment cap and assert the bytes and
sector offsets at the fake device. Hold one earlier write outstanding after
another has returned, then assert that fsync completes only after they
both retire and the existing flush and publication sequence runs.

| Row | Phase 3 starting ratio | W1 predicted ratio |
| --- | ---: | ---: |
| `disk.sequential-write` | 3.58 | 1.73 |
| `disk.fsync` | 4.03 | 3.87 |
| `network.scp-upload` | 2.06 | 1.99 |

Measured before and after ratios are pending. After the final host checks,
run one targeted ARM64 acceptance boot and one all-row matched sitting with
the current detached `origin/main` and the lane head. Calculate ratios
against each half's own Linux series. Use the DEV-123 sitting lock and
quiet-host rules and record both halves in Vigil. Apply the DEV-82,
DEV-105 and DEV-114 regression rules and profile named misses.
