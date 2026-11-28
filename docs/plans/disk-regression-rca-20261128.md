# ARM64 BreenFS disk regression

The two E6 after runs used the same ARM64 HVF rig shape and E6 toolchain.
Compared against its own Linux run, the second measured sequential write at
399.26× (222.281 s), create at 226.80× (10.231 s), and fsync at 78.75×
(64.821 ms). Round 1 measured 27.81× (9.758 s), 21.26× (0.885 s), and 5.59×
(3.502 ms).

## Code investigation

A regular BreenFS write copies data to dirty pages. Write pressure or fsync
then publishes the pending generation. Publication stages each device sector
as a held buffer, submits those buffers in LBA order, then issues the data and
superblock durability barriers. The ARM64 QEMU device is virtio-blk MMIO.

| Merge | Read of the relevant delta |
| --- | --- |
| #3321 | Enables x86 syscall IRQs, changes the x86 PCI queue locks and stores the existing ARM64 park IRQ baseline as a constant. |
| #3324 | Routes large allocations to spans or vmap. The 512-byte buffer payload and its Arc fit the slab classes. The MMIO DMA address conversion changes at queue construction. The post-merge E1-10 control measured an 11.08 s sequential write. |
| #3323 | Carries verified BreenFS data runs across read retries and only consults a pass’s deferrals if that pass ran. It does not add a staging or flush step. |
| #3327 | VirGL retirement changes GPU requests. The memory delta preserves successful frame allocation and carries a more precise error on failure. |
| #3322 | Adds mmap and fadvise readahead. The worker fills read windows. Ordinary writes and fsync do not issue windows. |
| #3330 | Preserves the payload-copy and Arc allocation sizes but makes allocation failure explicit. Replaces the buffer tree with one sorted vector; removing a cold sector and inserting a new sector can copy most of the live buffer entries under the IRQ-masked cache lock. The writable-mount registry is accessed only by claim and drop, and the flock registries serve advisory locking. |
| #3337 | Changes the x86 AHCI driver, outside the ARM64 virtio-blk route. |
| #3336 | Maps and retires buddy-backed kernel stacks for thread lifetimes. The isolated E1-10 series measured a 10.20 s sequential write. |
| #3339 | Extracts the same virtio-blk wait-slice and bootstrap deadline policy. ARM64 completion saves the blocked continuation before deferred reclamation. The BreenFS probe change is x86-only. |

The cumulative first-parent history also includes four merges outside the
disk path (#3325, #3331, #3333 and #3335). #3328 merges the E6 userland used by the
after runs and adjusts rig toolchain staging. The cache-only A/B holds those
inputs fixed. Issue [#3342](https://github.com/ryanbreen/breenix/issues/3342)
tracks their possible contribution to the residual create, stat and walk
gaps and specifies a round-1 versus current-userland A/B on a fixed kernel.

## A/B prediction

Use plain origin/main for A. Run B from a local-only commit with the block
entry index switched back to the tree, retaining the LRU links, the
fallible snapshot path and registry locks. The starts of the index scans and
ordered iteration should have the same results. The diagnostic tree
temporarily uses its original infallible insertion. B should cut the disk
regression without changing the durability sequence or device driver.

## Fix and deterministic check

Keep the ordered index and split its entry storage into bounded leaves.
Allocate a needed leaf and its directory capacity before moving any entry.
An insertion or eviction moves a leaf’s entries, and the small directory moves
only when adding or losing a leaf. Keep cache keys, LRU and FIFO admission
semantics, cache accounting, and I/O and error propagation.

The flat index first landed in `a9e251910` (#3330). On the measured main
head `6ff6877c`, the entry copies are at `kernel/src/block/cache.rs:226`
and `:237`. Both run under the interrupt mask at `:555`. The
per-sector staging loop is in `kernel/src/fs/breenfs/commit.rs:488–494`.
That multiplies the suffix copies by the number of sectors staged, including
when a 1 GiB write continuously churns a full cache.

Main and the local diagnostic commit `307cc10da` each ran five samples
per disk case. Each cell divides the Breenix median by the Linux median from
the same series pair.

| Row | Round 1 | Main | Main with tree |
| --- | ---: | ---: | ---: |
| Sequential write | 27.81× | 596.49× | 28.19× |
| Sequential read | 97.89× | 312.77× | 97.04× |
| Create | 21.26× | 220.35× | 34.93× |
| Stat | 59.11× | 87.65× | 63.30× |
| Unlink | 46.61× | 74.91× | 45.43× |
| Walk | 5.27× | 14.93× | 7.64× |
| Fsync | 5.59× | 121.18× | 5.15× |

Main and the diagnostic each recorded both guests in Vigil as
`disk-rca-main-20261128` and `disk-rca-minus-flat-index-20261128`.
Sequential write dropped from 221.551 s to 9.993 s and fsync from 80.581 ms
to 3.346 ms. Create dropped from 9.117 s to 1.436 s and retained a gap to
round 1.

The check at `71428254f` executes a real `BufferCache::write` with
`WriteGroup::Hold` against 63 resident clean sectors. The old code moves 85
resident records when it evicts a sector and stages the new one. The limit
is 16 records. The same check verifies eviction and submits the staged
data through the recording device.

DEV-39(2) detail: use eight-entry leaves in a deque to keep each leaf in a
slab and avoid copying directory records when a streaming workload
reclaims the first leaf or appends after the last.

The original acceptance run, `disk-rca-after-20261128`, measured 31
Breenix rows with the default case set. The PR records its seven disk
ratios against round 1.

## Review follow-up

The original leaf implementation retained one-entry leaves until their
last entry was removed. The tree diagnostic measured unlink at
1.171–1.287 s (45.43×); the first PR head measured 1.424–1.669 s (58.25×).
Both ranges cover five samples. The paired Linux medians were 27.72 ms
and 27.05 ms respectively.

DEV-39(2) detail: merge a leaf reduced to three entries or fewer with an
adjacent leaf when their total fits in six entries, and prefer the preceding
leaf's free tail for a key in a gap, because sparse directory entries increase
search and removal work and two spare slots prevent an immediate split.

The host check invalidates seven sectors in each of 32 leaves, then
invalidates alternating survivors. It counts leaf occupancy and directory
records shifted by deque insertions or removals, excluding deque capacity
growth. The first PR head left 32 one-entry leaves and shifted 85 directory
records in the second phase.

For the review run, keep the same rig and the diagnostic's fsync then
small-files order. Fsync establishes the preceding cache and disk state
and also exercises held writes. With fewer sparse leaves and splits, the
prediction is a lower unlink median than the first PR head, with the
diagnostic's 1.171–1.287 s range as the comparison. The host check identifies
the cost of sparse leaves in its fixture. The rig measures the net workload
effect.
