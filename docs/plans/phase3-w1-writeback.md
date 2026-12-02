# Phase 3 W1 writeback addendum

DEV-171, lane S. W1a keeps the BreenFS generation copy and sends it
through reused, driver-owned DMA frames. W1b is tracked in
[#3462](https://github.com/ryanbreen/breenix/issues/3462) and returns with
the E3-8b decision, after K5.

## W1a

- The old MMIO engine already allocated its 512 KiB of DMA frames at
  device setup. Submission copied into them and completion freed the
  **slot**. The S5 allocator samples therefore cannot be attributed to
  MMIO request allocation. BreenFS preparation allocates dirty-run
  scratch, a zeroed block-alignment buffer and the private extent copy.
  Reuse the dirty-run scratch across runs and borrow already aligned runs
  while preparing their private extents. Retain the private extent bytes
  through validation, I/O and publication.
- Size the MMIO pool from managed RAM and the direct descriptor ring,
  with header and status credits reserved for every slot. Allow one
  256th of managed RAM per device and one 128th across the new pools.
  Allocate
  contiguous runs of frames at device setup so adjacent pages can share
  a segment up to the device's `size_max`. Bound each chain by
  `seg_max`, its descriptor credits and its share of the pool. Use
  the existing small-chain path when the pool cannot be allocated.
- Give each slot exclusive custody of its storage from reservation to
  used-ring retirement and result collection. A valid used entry with
  a media error retires that attempt. A retry reserves its own slot.
  A stopped queue retains any unaccounted DMA storage until device reset
  proves quiescence. The existing stop path has no runtime reset.
- Send up to one device window from a prepared extent per cache-admitted
  call on the pooled MMIO path.
  Publish the first chain while later chains are still being copied. The
  reservation keeps that copy outside the engine lock and IRQ mask. Each
  chain's sector advances by its submitted bytes divided by 512. Retain
  the 64 KiB path for other backends. The block cache visits only entries
  present in each window during its IRQ-masked invalidation.
- Keep the 256-block REF bound, tail preservation and CRC calculation on
  the generation's copied bytes. Drain all data chains and the staged
  node writes before the first flush. Write the superblocks, issue the
  second flush and install the generation. [Virtio 1.2, sections 2.4,
  2.7 and 5.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html).

## Prediction before builds

| Row | Phase 3 starting ratio | W1a predicted ratio |
| --- | ---: | ---: |
| `disk.sequential-write` | 3.58 | 2.78 |
| `disk.fsync` | 4.03 | 3.95 |
| `network.scp-upload` | 2.06 | 2.03 |

Sequential write uses the plan's post-K1 reference. S5 measured 644 ms of
writeback CPU and 669 ms of summed wait in about 1.33 s. Use half of the
30.8% allocator CPU share (99 ms) for removing throw-away preparation
buffers and assume wider submission and overlap hide 30% of the wait
(201 ms). Keep the sampled copy and CRC costs. The 300 ms estimate gives
2.78x. The allocator and wait fractions are estimates, since the profile
does not isolate each allocation site or show how much I/O overlaps.

The fsync window is 88% idle and each iteration writes one 4 KiB data
block. Its metadata reads and two flushes remain. Credit roughly one
sixth of the 12% active share (2% of wall) for less staging and device
handoff, giving 3.95x. The upload row has no Breenix profile. Use half of
the original W1 model's 3.4% reduction for the retained-copy path, giving
2.03x. Its file-write share is an assumption from the gap plan.

## Checks and measurement

Each host check lands in its own commit with a red result. Run the three
checks once at the final head. Run one ARM64 QEMU acceptance boot and an
all-row matched sitting with a detached `origin/main` and the lane head.
Use each half's own Linux series, the DEV-123 sitting lock and the quiet
host rules. Record the four series in Vigil and apply the DEV-82,
DEV-105 and DEV-114 rules. Profile named misses.

The review adds a pool geometry and contiguous DMA check using the shared
queue engine and a stop-during-reservation check using the MMIO transfer
host harness, because the original custody fixture only used the generic
submission path.

## DEV-172 request replay and follow-up

The all-rows sitting reported median device requests of 603 → 718 reads,
696 → 812 writes and 64 flushes in both halves. Those counters come from the
system block cache and cover the sample's workload. The saved rig receipts
show 64–68 flushes per sample, while the bbench workload calls fsync exactly
32 times. The working disks were discarded at the end of each rig run.

For the host replay, use the production BreenFS mount and block cache over a
512-byte fake disk. Create the probe file, then drive the 32 appends of
4,096 bytes and the 32 description fsync calls from
`userland/bbench/src/io_work.rs` and `userland/bbench/rig.py`. Record
the operation, starting sector, sector count and caller. Compare
`71732f370` with `5b44e9414` on identical initial images. Run the two
archived pre-boot roots through both binaries with an in-memory write
overlay, so neither the kernel comparison nor the image comparison depends
on a previous replay's writes.

| Initial image | Reads in 32 append / fsync pairs | Writes | Flushes |
| --- | ---: | ---: | ---: |
| Fresh formatted fixture, both builds | 62 | 158 | 64 |
| Archived all-rows main root, both builds | 154 | 196 | 64 |
| Archived all-rows draft root, both builds | 154 | 196 | 64 |

Each matched image produced the same normalized request trace, including
the sectors and callers, on both builds. Both archived roots produced 125
metadata reads during append and 29 during fsync, and 100 staged node
writes, 32 data writes and 64 superblock writes during fsync. The archived
roots differ in their physical sector layout, with the same request counts
for the 32 individual append / fsync pairs. The local probe, traces and
normalizer are in `target/w1apool/round2/`. The replay starts before any
all-rows guest activity and executes the worker synchronously. It cannot reproduce or
attribute the extra 115 reads and 116 writes from the all-rows sitting.
The per-fsync count comparison already passes at `5b44e9414` on these
fixtures, so it cannot serve as the required red check.

Each append covers an aligned block. Both versions skip boundary reads
for it and invalidate the same sector keys when writing the extent. The
node submitter retains its 64 KiB cap, the direct node fallback handles
at most a 16 KiB node at a time, and both rig geometries support a whole
4 KiB superblock. The pooled path already held a lone data extent by
reference. Its growing copy required two adjacent extents in the prepared
generation. These paths and the replay provide no source attribution for
the rig delta. DEV-173 authorized the targeted pair on the identical
request traces. The all-rows fsync request increase stays in #3463.

At `c48cb3fc5`, each pooled data extent went straight from its
CRC-covered bytes, splitting at the device window when necessary.
A single large extent could still fill multiple chains. The fallback
device path kept the 64 KiB join. `79a850457` checked that the pooled
path sent the original slices separately.

Store the pool's physical base before leaking each DMA allocation for
the device lifetime. The fallback stores physical bases and the queue's
`DirectMap` adds the direct-map offset. Keep the existing stage, submit,
flush, superblock and install boundaries.

The staging test failed with the join and passed with the direct slices.
The existing pooled-publication ordering check passed in the same
final-host run. The x86-64 and ARM64 release builds passed. ARM64 emitted
the existing pinned Rust `core` future-compatibility notice.

## Pooled small-file writeback review

The Major remains open. At `c48cb3fc5`, `PreparedCommit::write_cached`
disables the adjacent-extent join when a device advertises a write window.
Each short extent takes its own synchronous `BufferCache::write_uncached`
call. The `79a850457` check requires those separate original slices to
reach the device.

The ten saved DEV-173 ARM64 QEMU receipts per half give these medians.

| Measure | Main `71732f370` | W1a `c48cb3fc5` |
| --- | ---: | ---: |
| Small-files device write calls | 994.5 | 10,314 |
| Small-files create (ms) | 283.6 | 514.7 |
| Small-files unlink (ms) | 263.4 | 327.7 |
| Small-files wall time (ms) | 584.9 | 890.3 |
| Directory walk (ms) | 2.58 | 4.53 |

The earlier all-rows sitting at `7733f4dcb`, with pooled joining still
enabled, recorded a median of 547 small-files device write calls. That
sitting used a different case order and guest reuse. The measured walk
increase in the DEV-173 pair has no separate code attribution.

DEV-172(2b) called for removing the staging copy. Restoring the 64 KiB
join on pooled devices reintroduces a copy before the pool fill.
`PreparedCommit` holds separate extent allocations, and both
`BufferCache::write_uncached` and `BlockDevice::write_blocks` accept a
single contiguous slice. The MMIO transfer copies that slice into a
reserved slot before publishing the chain. Filling one slot from several
prepared extents would require a multi-slice submission contract across
the filesystem and block layer. DEV-174 authorizes the bounded staging copy
and leaves multi-slice submission for a later decision.

### DEV-174 bounded join

The publisher joins adjacent short extents into at most 64 KiB of
scratch on either device path. The frozen generation takes the writable
mount's scratch buffer at freeze and returns it on successful install,
using the existing mount exclusion. It reserves the buffer on first
use and falls back to individual writes if the reservation fails.
Joined bytes are copies of the prepared CRC-covered bytes. Each write
completes before the publisher clears the scratch for the next run.
Large extents continue to use the device's write window directly.

The host replay uses bbench's 100 shards of 100 files and its 128-byte
payload. A fixed worker tick after each shard makes publication
deterministic without using wall time. Main `71732f370` issued 12,810
device writes. The same replay with pooled geometry at `c48cb3fc5`
issued 22,084, including 15,188 during create versus main's 5,914.
The replacement join check at `5b44e9414` saw a 128 KiB data request
for 32 adjacent blocks. It drives two pooled commits and checks the
write shapes, exact device bytes and allocation on the second commit.
The allocation check ends at each data submission because the cache
allocates separate metadata scratch after the data writes.

The targeted ARM64 sitting follows the all-rows disk order, fsync,
small-files, walk, sequential, with ten samples per case per half on
one guest per half. The expected effects are fewer small-files writes
and lower create and unlink medians, with less spillover into walk.
Fsync runs before small-files. The full sequential extent path keeps
the device window and should retain at least half the original log drop.

The existing commit-thread integration target checks the host callers of
`PreparedCommit::write_cached`. Before updating the fixtures,
`cargo test --manifest-path tools/breenfs-host-tests/Cargo.toml --test commit_thread --no-run`
failed at `936b6bff5` with `E0061` at its four calls.
The fixtures supply an empty join buffer per call because they exercise the
publisher directly, outside the writable mount that owns the reusable scratch.

## W1b: direct DMA from cache frames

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

### Deferred design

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
