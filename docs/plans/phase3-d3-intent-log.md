# Phase 3 D3 BreenFS intent log

Lane S, December 2, 2026. Design for review under DEV-200(3) and
DEV-198(3). D3 moves logical metadata edits out of the foreground B-tree
transaction and makes a durable log prefix sufficient for sync completion.
The copy-on-write (COW) trees remain the checkpoint and long-term storage
format. DEV-202(3) parks implementation until the per-operation create and
unlink attribution reports. Then rank D3 against the fixes that attribution
identifies, by geomean gain per hour.
[Phase 3 gap plan, S2–S5 and rank 11](phase3-gap-plan-20261201.md)

## Volume layout and compatibility

The on-disk byte order, block and node sizes, superblock rings, and tree
items follow [BreenFS v1](../fs/breenfs-format.md). D3 assigns incompat bit 1
(`INTENT_LOG`, so `BASE | INTENT_LOG = 0x3`). The new fields occupy the
superblock's reserved bytes and are covered by its existing CRC.

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 296 | 16 | `log_id`, a nonzero identifier created when the log is initialized |
| 312 | 8 | `log_start`, partition-relative block, aligned to 64 blocks |
| 320 | 4 | `log_slots`, count of 64-block (256 KiB) slots, 32–256 |
| 324 | 4 | Must be `0` |
| 328 | 8 | `next_group`, group sequence just beyond this checkpoint |
| 336 | 8 | `next_lsn`, record sequence just beyond this checkpoint |
| 344 | 8 | `retain_group`, the preceding checkpoint's `next_group` (1 at initialization) |
| 352 | 3744 | Must be `0` |

Mkfs reserves one contiguous, fixed 8–64 MiB run between the two rings, outside
the boot area. Its default is 1% of volume capacity rounded down to whole slots,
clamped to 32–256 slots. The range is excluded from REF, DEAD, FREE, PENDING,
`free_blocks`, reservation grants and discard. A1 gains this reserved interval.
Valid v2 slots of one volume must agree on UUID, `log_id` and geometry. A/B
copies of a generation must agree on roots and cursors. Group `g` starts at
`log_start + 64 × ((g − 1) mod log_slots)`. `next_group` and `next_lsn` start at 1. `retain_group`
is at least 1, at most `next_group`, and within one ring of it. Sequence
numbers and checkpoint generations are monotonic. The writer refuses a new
reservation if it would exhaust the representable sequence space.

**PR 4 selects the format per volume.** The existing boot, persistent boot
and explicit mount entry points keep their mount flags. After validating
the superblock envelopes and checking that they agree on format, select the
recovery and write path by the incompat bits of the volume.

| Validated incompat bits | Writable mount path |
| --- | --- |
| `0x1` (v1) | Existing v1 writer |
| `0x3` (v2) | D3 replay and intent-log writer |

A valid v1 volume keeps v1 recovery on read-only and writable mounts.
Preserve existing read-only flags, device restrictions and frozen-root
restrictions. PR 4 opts in a volume by explicitly creating a v2 image with
`breenfs-mkfs --format=v2`. Existing v1 roots and default image creation
continue to use v1. Format conversion belongs to the offline tool in PR 5.
DEV-39(2) detail correction. The v1 branch retains writable mounts because
the existing suite and persistent boot callers both request the v1 writer.
[Boot mount](../../kernel/src/fs/breenfs/boot.rs#L26)
[Persistent boot](../../kernel/src/fs/vfs/boot.rs#L168)
[Current v1 slot validation](../../kernel/src/fs/breenfs/format.rs#L453)

**v1 volumes use an offline, out-of-place upgrade.**
The converter takes an offline, checked v1 source, makes a block-preserving
copy on a detached target, and reserves a suitably aligned run from genuinely
free space in that copy. It accounts for that range in a new space root,
initializes an empty log with a fresh `log_id` and clears the old ring slots
on the target. It preserves volume and root identity, snapshots and sharing,
and writes and flushes the v2 roots and rings in commit order. The target is
eligible for activation after an independent full check and a manifest
comparison across roots. Historical v1 ring generations remain accessible
on the source image. An interrupted conversion is restarted on an offline
target, using the intact source. If there is no suitable free run or room for
the conversion's COW edits, conversion returns ENOSPC. This avoids a
partially converted live root and prevents an old reader from selecting a
stale v1 checkpoint after v2 advances. V2 readers refuse mixed v1/v2 or
unknown-incompat slots with valid envelopes. D3 defines the log feature.
The audit's back-reference and inline-file proposals need their own layouts
and review. Keep the persistent-volume cutover coordinated so this design
need not trigger an early conversion. [v1 format §§2.1, 2.5, 2.8–2.9](../fs/breenfs-format.md)

## Log encoding

A **record** contains one accepted logical edit, including its namespace and
data effects. A **group** is the contiguous append and recovery unit and
contains a consecutive run of records. There is one writer per volume, even
when more than one BreenFS root is attached. Each group fits within one slot.
Write only the occupied prefix, rounded up to a block, so a small sync need not
write 256 KiB. Unwritten blocks in a slot are ignored. Integers are packed
little-endian. Use the existing BreenFS CRC-32C implementation (reflected
polynomial `0x82F63B78`, initial and final XOR `0xFFFFFFFF`, test vector
`123456789` → `0xE3069283`). [BreenFS checksums](../fs/breenfs-format.md#2-on-disk-format)

| Group header offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | Magic `BREENFSL` |
| 8 | 4 | CRC-32C over byte 12 through the last byte of the written blocks |
| 12 | 2 | Group format 1 |
| 14 | 2 | Header size 80 |
| 16 | 16 | Filesystem UUID |
| 32 | 16 | `log_id` |
| 48 | 8 | Group sequence |
| 56 | 8 | First record LSN |
| 64 | 4 | Record count, 1–1024 |
| 68 | 4 | Bytes used, including header, at most 262,144 |
| 72 | 2 | Number of written 4 KiB blocks, `ceil(used / 4096)`, 1–64 |
| 74 | 6 | Must be `0` |

Records follow at byte 80. The end of the last record equals `used`, and the
remaining bytes of the last written block must be `0x00`. The CRC covers that
padding. Recovery checks the placement, identity, lengths and checked
arithmetic before reading beyond the first block or allocating storage. It
checks the group CRC before consuming records.

| Record header offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 4 | Record size, including header, 36–16,384 bytes |
| 4 | 4 | CRC-32C over bytes 0–3 followed by bytes 8 through the end |
| 8 | 8 | LSN, implicit successor of the previous record |
| 16 | 2 | Action count, 1–64 |
| 18 | 6 | Must be `0` |
| 24 | 8 | On-disk root ID |

Each action is `tag:u16, length:u16` (including these four bytes), followed by
its packed fields. Actions appear in dependency order and consume the record
exactly. Verify the record and its actions before applying any part of the
edit. Complete groups with unknown tags, illegal actions or bad record checks
are format errors. Root IDs, inode IDs and directory cookies are assigned
once at admission. Recovery uses the recorded IDs and timestamps and applies those actions
by ID. These are the logical edit forms for format 1.

| Tag | Body in wire order |
| ---: | --- |
| 1 | Set inode — `ino:u64`, 128-byte inode using the v1 encoding. Preserve an existing inode's birth generation. For a new inode encode `created_generation = 0` and fill it with the applying checkpoint generation. Encode `nblocks = 0` and derive the resulting count from the extent map. |
| 2, 3 | Add/remove directory binding — `parent:u64, cookie:u64`, v1 directory record (child, kind, length, name). Remove must match the recorded identity. Update both name and index items together. |
| 4 | Drop inode — `ino:u64`, when the normal directory removal or orphan finalization rules allow deletion. |
| 5, 6 | Set/remove orphan — `ino:u64`. |
| 7 | Set symlink target — `ino:u64, length:u16, bytes[length]` (1–4095). |
| 8, 9 | Set/remove xattr — `ino:u64, name_length:u8, value_length:u16, name[name_length], value[value_length]`. Remove uses `value_length = 0`. Name and value bounds follow v1. |
| 10 | Write inline log data — `ino:u64, offset:u64, length:u16, bytes[length]` (1–4096) for the admitted byte range. Apply to the preceding view with v1 hole and EOF semantics. Checkpoint writes ordinary extents. |
| 11 | Write prepared extents — `ino:u64, first_file_block:u64, run_count:u16`, then each `start_block:u64, block_count:u16, crc32c[block_count]:u32`. Runs are in logical order, 1–256 blocks per run and at most 257 blocks total. Each names full post-image pages including the edges of a partial write. |
| 12 | Truncate data — `ino:u64, size:u64`. A shrink masks prior pages and zeroes the new tail. Existing TRIM processing handles bounded extent reclamation. The inode action records the resulting size and times. |
| 13 | Create empty root or snapshot/clone — `source_root:u64` (`0` for empty), `flags:u32, ctime:12 bytes, name_length:u8, name[name_length]`. The record's root ID is the assigned new ID. A clone refers to its source at the immediately preceding LSN. |
| 14, 15 | Remove root (empty body), or rename root (`ctime:12 bytes, name_length:u8, name[name_length]`). The record's root ID is the victim. |

ID high-water marks come from the checked checkpoint and the assigned IDs in
replayed create actions, including creates later removed in the same batch.
The worker folds expected inode, directory, extent and space changes only if
it preserves that result and the ordered effects of barriers such as a
snapshot. An overwrite rename records both removals, destination insertion,
parent and victim inode results, and orphan disposition in one record. A
directory cookie allocated for a rename is part of that record. Ordered
atime, explicit time and mode changes use inode actions. Deferred final close,
trim completion and DEAD reaping use bounded work; final close cannot bypass
the logical orphan transition. Recovery completes the log before mount-time
orphan and trim cleanup. A crashed process's open reference is gone.

The fixed action bounds cover full-length names, an overwrite rename, a
maximum xattr and a full symlink target. A write over 4 KiB names staged
extents. Cap an admitted write part at the smaller of the existing dirty-pool
part bound and 1 MiB, so even an unaligned part spans at most 257 blocks. In
the worst case those blocks require 257 one-block runs, or `257 × (8 + 2 + 4)
= 3598` descriptor bytes plus fixed fields. A larger write uses the existing
partial-write and offset-ownership path. Failure of a later part leaves the
already accepted prefix; a sync write reports only a durable successful
prefix. Mapped writes enter the log as immutable page versions at the
existing write-protect/copy fence. [Current admission and split-write path](../../kernel/src/fs/breenfs/vfs.rs#L4764)

## Foreground view and workers

1. Under the existing mutation admission order, resolve names against the
   current view, check permissions, capture times, and reserve the record,
   overlay slots, payload frames, log space and the data/metadata COW budget.
   Check representability before accepting an edit, including the 6144-byte
   collision-bucket limit and the tree-height limit. Near a structural limit,
   preflight the edit before admitting it.
   A cold read stages its inputs outside mount exclusion and retries with a
   version check. Only after that fallible phase succeeds does admission
   assign the LSN, append to the in-memory queue and publish the entire
   overlay change together. Release exclusion before I/O, pressure waits and
   wake delivery. Ordinary admission publishes overlay edits alone. A read
   can still traverse the checkpoint on a cache miss.
2. Readers pin a consistent `(checkpoint, overlay, view version)` and see the
   latest admitted edit, including edits from an older sealed group and the
   active group. The overlay indexes inode attrs, names, dir cookies and
   logical extent/page ranges. A tombstone stops lookup into an older view.
   Reads merge dirty/page-cache data and the overlay before the pinned tree.
   Truncate and unlink hide stale cache versions immediately. An unlinked
   open file stays usable through its pin. `getdents64` merges by cookie,
   removes tombstoned entries and retains the cookie of a surviving entry.
   Name and attr caches consume the same version and mutation notification.
   Readers holding the old base can finish with their pins. The install
   cannot return a negative lookup or old attrs in a window after an admitted
   edit.
3. The append worker can pack several edits per group. Admission charges an
   actual slot ticket when starting each group and accounts for the group's
   byte and record limits. A sync request seals the group containing its
   target (and can include later records already packed in it). Age, dirty
   pressure and occupancy also seal groups. For bulk operations, admission
   charges the worst-case descriptor bytes and retains immutable page versions
   under the LSN. Later writes COW those versions. Append preparation assigns
   home addresses and computes run CRCs from those same pages. The accepted
   edits and their order are immutable after seal. For extent actions, write
   the reserved COW home blocks and establish their durability **before**
   issuing the group. Use an ordered prerequisite flush for completed bulk
   writes if their durability is still unknown.
   Inline log data has no separate home write in this phase. Submit one
   contiguous append for the occupied slot prefix, then wait for completion
   and flush the device. A device with a smaller request limit may split a
   large group into requests, with one flush after all complete. At most one
   unflushed group may have write requests submitted. Sealed successor groups
   can accumulate in memory. On success advance the durable LSN through the
   group and pay its sync receipts independently of checkpoint progress.
   Bound checkpoint I/O submissions so an append can proceed between runs.
4. The commit worker freezes an immutable **durable** prefix of whole groups,
   from `next_group` to a chosen sealed boundary (initial cap 4 MiB of log or
   4096 records, with room for at least one full group). It applies the
   accepted actions in order to a private COW transaction, batching updates
   to the same leaf and aggregating delayed references. Prepared extents
   transfer to the tree allocator after validating ownership and checksums.
   Inline writes become regular dirty extent materialization in that batch.
   Encode the resulting nodes once. Flush node and data writes, write the
   A/B slots with roots and the matching next-group and next-LSN cursors,
   then flush again. To create a snapshot or clone, admission reserves a
   singleton group with a boundary on either side. The logical root pins its
   source view at the preceding LSN. The commit worker checkpoints through
   the preceding group first, then checkpoints the new root and its shared
   reference as one generation. Preserve existing attachment and snapshot
   ioctl fences. No later action can overtake a failed or parked batch in the
   tree checkpoint order.
5. Install the new base, its free-space accounting and the remaining overlay
   in one short critical section. Dirty-page versions, name tombstones and
   inode snapshots covered by the new base can be retired after the swap
   and the release of old reader pins. Leave entries from newer LSNs in
   place. Refresh a cached value only if it still names the version being
   retired. The foreground needs no replay onto a replacement scratch tree.
   Revoke stale block-cache aliases before any new extent can be named.
   [Existing publication contract](../fs/breenfs-design.md#25-transactions-commit-and-recovery)

**DEV-183 carry-over.** A first preparation allocation refusal parks the
frozen batch N and discards only the private preparation attempt. N and its
resource ownership stay intact. New operations may enter N+1 within their
reserved budgets and read the combined view. Restart N from the same immutable
input, with the same grant ownership and checkpoint bounds, using the protected
reservation described below. A refused first append preparation similarly parks
its sealed group, and the append cursor cannot pass it. Sync receipts stay with
their target LSN, including while append preparation is parked. Once the
append is durable a sync receipt can complete while checkpoint N is parked.
Separately, checkpoint receipts such as a final clean unmount wait for the
checkpoint's durable installation. Settle grants exactly once per installed
checkpoint generation. Moving claims into the installed FREE/REF/PENDING
accounting, horizon holdbacks and quota counters is one install, so later
admission neither double-charges nor double-allocates. Only installation can
settle a generation. Release memory and deliver owed wakeups outside
exclusion. [D2 attribution and retry contract](phase3-d2-foreground-edits.md)

## Sync and crash cuts

A sync caller first captures its required LSN under admission and supplies
any pending mapped versions/touches through the existing freeze fence. This
keeps the current whole-volume prefix semantics, including directory and
write-before-rename dependencies. `fsync`, `fdatasync`, `syncfs`, `sync`,
`msync(MS_SYNC)` and `O_SYNC`/`O_DSYNC` writes use receipts for the resulting
prefix. A file-scoped request may start with that file's dirty/last-change
state, and its receipt covers the volume prefix through that LSN. A clean
request checks prior writeback errors and an already durable target and can
return without issuing I/O. For a dirty target in one ready group, **fsync is
one append and one flush**. Another waiter can join that group. The 4 KiB
append workload fits in that path, including its first create. Large dirty
prefixes may span groups, and bulk data or mapped pages may first need
writeback or copying. Those costs must appear in sync timing when a caller
waits for them. Success requires the record and its replay data to be on
stable storage. A device without a usable durability
primitive cannot mount v2 writable.

The append flush acknowledges a prefix. The checkpoint's final flush
publishes roots plus a cursor over that prefix. Its `retain_group` is the
previous checkpoint's `next_group`. Reuse starts only after both new
superblock copies are durably published and installed. It may overwrite only
groups strictly below the new `retain_group`. This keeps the replay suffix
available from either of the two durable checkpoint generations and keeps
BreenFS's existing two-generation COW node/data reuse rule. Clearing a slot
requires the same reuse permission as appending to it. Ring wrap changes the
expected sequence, so stale bytes from the previous lap cannot extend the log.

At mount, select the newest CRC-valid v2 slot pair or surviving copy, then
validate that generation's roots. Under the write/flush crash model, an
intact higher superblock necessarily has its roots on stable storage. If
those roots fail verification, fail closed for corruption, because skipping
to an arbitrarily old root can skip already-reused records. If the attempted
higher generation has no intact slot, use the newest surviving generation
and its retained suffix. Apply the existing repair of abandoned slots and
missing mirrors after reserving the replay workspace and before enabling the
writer.

Scan at the selected checkpoint's `next_group` and `next_lsn`, at most one
ring. Validate the group sequence, UUID, log identity, whole-group CRC,
record CRCs, action semantics and data dependencies before making the group
visible. Accept a consecutive prefix only. A stale, empty or torn first
unusable slot marks the tail if there is no valid later group in the live
sequence window. Count the retained prefix against the one-ring bound.
Check the remaining physical slots for later valid groups in that window
before treating a gap as the tail. Mount/fsck must report a gap before a later
valid group, an I/O read error, or an invalid action or extent in a CRC-valid
group. A power loss can tear the last unflushed append, which has no later
group submitted. A full,
valid group can survive before its flush returns and is recoverable. CRC
protects the specified torn-write model with the normal checksum collision
limit. An isolated CRC failure at the very end has the same on-disk evidence
as a torn append. This model assumes successful flushes retain their bytes
across power loss. Scrub and the checker report observed damage.

Replay applies the prefix in order to COW trees and publishes only whole
group boundaries. If replay crashes before a checkpoint is visible, the
next run starts at the same base and reapplies to fresh private state. If
its slot survived with verified roots, its cursor skips the exact installed
prefix. This applies a link-count or file-offset change and assigns its inode
ID or cookie once in the reachable state. On a writable mount, after the scan
and before permitting a new append, clear the first block of a discarded torn
tail slot and flush. This keeps stale fragments from a failed append attempt
from being used as evidence for a later attempt at the same sequence. If the
log is full, the first unissued sequence maps to a retained group. Leave that
slot intact and checkpoint to make room. Replay and mirror repair must
finish before operations are admitted. Read-only recovery
constructs an equivalent read view in scratch state and writes no sectors.

| Power cut | Required recovery |
| --- | --- |
| Before append, including a bulk data prerequisite cut | Prior prefix. Unreferenced staged home bytes have no authority. |
| During append or before its flush succeeds | Prior prefix, or the complete validated group. Drop a torn group including its first record. |
| After log flush, before or during checkpoint preparation or COW writes | Replay through the durable group. New tree blocks without a published root are unreachable. |
| During either superblock write or its final flush | Old roots plus replay, or verified new roots plus their shorter suffix. Both paths include the acknowledged prefix. No reuse yet. |
| After checkpoint install, including during wrap or replay-tail repair | Use matching roots and cursor. An older physical slot cannot impersonate a new absolute sequence. A cut during tail repair can repeat that repair. |

A write/flush EIO has an unknown durability outcome and stops later on-disk
writes on that mount. Fail unresolved receipts with EIO and preserve existing
per-description writeback error reporting. Prior successful receipts still
have the durable prefix. A complete final group or valid checkpoint slot may
survive the failure. Leave those bytes in place for recovery.

## Space and memory pressure

**Checkpoint retry (DEV-202(2a)).** With a full ring, the admitted overlay
and pinned pages can hold the memory that only checkpoint installation can
release. At writable mount, take a protected memory reservation before
replay begins. Size it to carry one maximum checkpoint batch under the
4 MiB and 4096-record caps from preparation through durable installation.
Only the checkpoint retry draws on it. Ordinary writers and the append
worker use their own budgets. If the first preparation is refused, discard
the private attempt and retry the same frozen batch with
its original grants and boundary, as required by DEV-183. The protected
retry can run without waiting for general allocation or unrelated reclaim.
The reservation becomes available to the next retry when the current retry
releases its workspace.

**Review M1 open (DEV-39(2)).** The two input limits do not size the
reservation. A group of 1024 single-action `Set inode` records uses 176,208
log bytes including the group header. Four such groups fit under the batch
limits. On a tree with a different leaf for each edited inode, the 4096 leaf
encodings alone occupy 64 MiB at 16 KiB each, before interior and space nodes,
decoded state or inline data. The audit's fixed heap is historical. Current
Breenix backs large allocations with frames, so writable mount still needs
an explicit workspace size that it can reserve up front.
[Node size](../../kernel/src/fs/breenfs/format.rs#L6),
[encoding lifetime](../../kernel/src/fs/breenfs/commit.rs#L815),
[heap allocator](../../kernel/src/memory/heap.rs#L1)

The proposed byte cap would stop the initial freeze before the next whole
group exceeded the reservation. A retry would keep that frozen boundary.
Even the first format-valid group can need 16 MiB for leaf encodings alone.
A cap below its peak workspace can strand the durable head outside the
checkpoint batch. The v1 COW estimate charges filesystem blocks. Current
restart preparation also copies the mount's space state, whose size depends
on the existing FREE, DEAD and PENDING entries. The coordinator needs to
decide how admission and recovery ensure that the first whole group
fits, and how the retry accounts for mount-wide scratch, before the mount
can promise a concrete reservation size.
[Block estimate](../../kernel/src/fs/breenfs/reserve.rs#L53),
[restart copy](../../kernel/src/fs/breenfs/txn.rs#L510),
[space-state copy](../../kernel/src/fs/breenfs/txn.rs#L116)

**Mount replay (DEV-202(2c–d)).** Compute a workspace bound from the validated
ring geometry. The retained groups and accepted suffix together occupy at
most `log_slots × 256 KiB`. Use the per-slot record, action and extent bounds
to size the decoded state and the ownership table, including the worst case
of fragmented prepared extents. Include validation scratch and the maximum
scratch for applying and publishing one batch, reusing it across batches.
For read-only recovery, budget the scratch view for the whole accepted suffix.
Reserve the workspace before the first replay COW allocation and before any
disk write, including slot, mirror and torn-tail repairs. If the reservation
fails, abort the mount with `ENOMEM` and leave the volume untouched. A
writable root falls back to the read-only mount path with the log intact.
Release the writable attempt's reservations before the fallback reserves
space for its scratch view. If that reservation also fails, return `ENOMEM`
without mounting the root.

Verify two deterministic states in the implementation:

1. Fill the ring and exhaust general allocation. Refuse the first preparation
   of a maximum frozen checkpoint batch while a writer waits for log space.
   Verify the waiter released its memory reservations, the protected retry
   keeps the batch boundary and grants, and durable installation frees space
   for the waiter to re-reserve and admit its edit without unrelated reclaim.
   For M1, use four consecutive groups of single-action records touching
   distinct leaves. Once the reservation policy is decided, drive the byte
   limit before the log-byte or record limits, and verify progress when the
   first whole group is at the permitted memory bound. Exercise the same
   group at the head of a crash image to verify writable replay can apply it.
2. Mount a crash image at the maximum reachable combined retained prefix and
   durable suffix, with fragmented prepared extents. Put a later group's
   prepared extent in the earliest otherwise-free run. Verify the claim pass
   completes before any COW allocation, that replay skips the claimed run, and
   that both writable and read-only replay produce the exact bytes and IDs within
   the ring-derived bound. Refuse the workspace reservation on the same image
   and require `ENOMEM`, an empty device write trace and the writable-root
   read-only fallback with the log intact.

Admission reserves a slot or bytes within its already charged active slot,
new data blocks, worst-case COW path/split and shared-tree refcount work,
and overlay/record/page memory. Preserve `global_reserve` and its restriction
to operations that free space. Derive conservative metadata credits from
bounded tree heights, changed keys and shared-node fanout as in v1 §2.8.
Exact B-tree planning runs against the frozen prefix. Retain a separate
checkpoint/bootstrap budget for tree and space housekeeping to advance a
full ring by checkpointing existing groups. A checkpoint or an additional
checkpoint with the same LSN may advance `retain_group` without an append.
No fsync needs a new slot for a barrier record. Each admitted record has
already paid for its eventual group and checkpoint.

Use one space ledger for tree allocations and the physical home extents of
outstanding groups. Allocate prepared home extents only from ranges that
are free under the two-generation reuse rule, with no conflicting claim
from the checkpoint worker or another record. The worker and appender
allocate through that ledger even when a snapshot of FREE still includes
blocks reserved by a later group. During recovery, complete the claim pass
over the retained groups and the entire accepted suffix before allocating
any COW node or inline-data block, including for the first replay group.
Reject a collision with another claim, the rings, the log or an unrelated
live extent. Hold external ranges referenced by retained groups even if a
later edit dropped the file reference. Derive those holds on recovery by
scanning from `retain_group` through the valid tail, and validate the
retained groups needed to establish that coverage. Require the older
subsequence to terminate exactly at `next_group` and `next_lsn`. A hold may
overlap its own adopted REF/PENDING.
Count it once.
Release a hold only after the group is reusable, the tree allocator's
quarantine permits reuse and earlier reader pins have drained. Staged home
bytes for an unsent or torn group are free after recovery once those checks
and tail repair complete. This prevents an earlier replay allocation from
landing on data for a later group and preserves the older checkpoint's replay
sources.

A full log initiates append/checkpoint progress outside exclusion. Under
DEV-202(2b), a writer releases its provisional memory reservations before
sleeping on the space-progress event and holds no memory reservation while
asleep. After waking it revalidates and re-reserves for admission. At the
admission boundary return ENOSPC without
a visible edit when neither the log slot nor the data/COW grant can be
obtained after the allowed progress attempt. A freeing operation can ask
for the reserved filesystem blocks but cannot overwrite a live log slot.
Its log space is recovered by checkpointing first. Refusal before admission
for record, overlay, pin or staging memory returns ENOMEM after bounded
reclaim and retry. The refusal leaves no LSN hole or partial edit. After
admission a transient ENOMEM parks the append until memory is available or
sends checkpoint preparation to the protected retry. Both paths yield
without latching the mount read-only or paying a receipt early. Reserve
queue, receipt and append-worker scratch resources for forward progress.
Charge variable overlay and
page memory to the mount/dirty budgets and throttle before pins can exceed
that budget. Unexpected ENOSPC after admission is an accounting defect.
Preserve the log and fail the checkpoint visibly. A recovery retry must be
able to honor the original credits using the same conservative per-action
bounds and the disk's checkpoint reserve.

## Checker and host tools

- `breenfs-check` (fsck) independently decodes v2 slots and records. It checks
  the checkpoint's S/N/A/F invariants, the log reservation, retained cursor
  coverage, consecutive groups, and bounds and references in the replayed
  view. It validates prepared data CRCs needed to accept replay, even in
  ordinary mode. `--full` additionally checks data CRCs and v1 EOF padding
  throughout the checkpoint and recovered view. The checker warns about a
  torn tail with its group and slot, and reports an interior gap or an invalid
  complete group as an error. Keep existing exit statuses. The checker
  operates on scratch state and leaves the source image intact.
- `breenfs-extract` defaults to the recovered view using the production
  scanner on read-only scratch state. An explicit historical generation
  means that checkpoint alone. Report the generation and replay extent in a
  log inspection command or dump metadata. `owners` accounts for the log
  interval and for live staged extent ownership. The kernel `scrub` walker
  must account for live log/retained extent CRCs as well as tree REFs.
- `breenfs-mkfs --format=v2` writes a checked empty ring and v2 slots. Keep
  explicit v1 image generation until rollout. The offline converter and
  host crash-image fixtures use the two readers to compare logical results.
  Install/image and recovery tooling must recognize v2 before any converted
  persistent volume is selected. [Current checker interface and invariants](../fs/breenfs-format.md#5-checker-interface-and-recovery)

## Implementation split and check-first oracles

| PR | Change | First commit and deterministic oracle |
| --- | --- | --- |
| 1 | This design and the D6 attribution | Review the exact crash cuts and the prediction arithmetic. The design review checks below cover v1 mount selection and the hello-object forecast. |
| 2 | v2 slot and group codec, safe ring reader, independent checker format layer | Feed raw v2 images with a complete group, an old-lap group, and a sector-torn tail, plus an interior gap. Compare exact recovered LSNs and diagnostic classes. V1 rejects the valid v2 fixture. Set the published packed format before enabling v2 mounts. |
| 3 | Ordered apply, shared reservations, COW checkpoint, replay and host tooling | In the existing crash-image device, force cuts around bulk prerequisite flush, append, both checkpoint fences and wrap. Use one sequence containing a hard link, overwrite rename, append and snapshot, with an exact namespace/byte/ID model. Crash recovery itself before and after a slot write and compare the model again. The old writer cannot recover the log-only durable sequence. Force a later group's staged extent into the earliest otherwise-free run and verify earlier replay allocations skip it. |
| 4 | Kernel foreground overlay, bounded workers and sync receipts on explicitly created v2 volumes | Drive a fixed interleaving: refuse the first append preparation, admit a newer edit while it is parked, then let append flush succeed while the checkpoint is parked separately. Assert exact old/new reader views, blocked-then-paid receipts, and one grant settlement after install. Drive the same fixture with a full ring and an admission allocation refusal. Require 0 foreground tree edits per warm create/unlink and one successful append plus one flush for a ready, dirty 4 KiB `fsync`. As a control, a v1 image mounted writable through the same entry point still edits trees and waits on whole-generation publication. Remount it and verify the bytes. |
| 5 | Offline conversion and rollout tooling | Convert a populated v1 fixture with a snapshot and writable clone. Cut the detached target at format publication and verify the v1 source still checks and matches its manifest. Validate the completed target with the independent checker and compare per-root manifests and sharing; force a reservation failure. V1 tooling cannot create a valid upgraded image. |

Put each implementation oracle in its own first commit. Drive the production
path with a fixed state or interleaving and show it red before implementation.
Run the reached checks once on the final code state. DEV-30 excludes effort
suites. A focused acceptance boot or matched performance pair for implementation
requires the corresponding lane brief. This PR requires neither.

### Design review checks

- Apply the mount policy to a writable suite root and a writable persistent
  root, both with a valid `BASE`-only superblock (`incompat = 0x1`), on the
  first kernel with PR 4. Both must select the existing v1 writer. In PR 4's
  host fixture, use a v1 image with the combined v1/v2 mount path, request a
  writable mount, create and fsync a file, then remount and verify its bytes.
- Recompute the hello-object row from the five successful `wall_ns` receipts
  on each guest in `d2lock-after-20261202`. With only aggregate fsync
  timing from `d2lock-miss-20261202`, use the measured Breenix median
  directly in the D3 estimate.
  The predicted ratio must equal the paired baseline to three decimal
  places.

## Predictions against current main

The baseline is five receipts per guest in `d2lock-after-20261202`, at
Breenix `2e92aedd0`, the same source tree as main `449d4a7e3`. The preceding
half `d2lock-before-20261202` used `c87783fad`. The ratios in DEV-196 and
DEV-198 come from that sitting (ledger lines 689, 691 and 695). Use the
paired Linux medians as fixed denominators for this design calculation.
Times below are milliseconds per row, except `disk.fsync`, which is per call.

| Row | After-half Breenix / Linux | Main ratio | D3 predicted Breenix / Linux | D3 ratio |
| --- | ---: | ---: | ---: | ---: |
| `disk.create` | 256.878 / 41.636 | **6.17×** | (256.878 − 8.625) / 41.636 | **5.96×** |
| `disk.unlink` | 167.502 / 26.501 | **6.32×** | (167.502 − 8.955) / 26.501 | **5.98×** |
| `disk.fsync` | 1.753 / 0.5454 | **3.215×** (about 3.2×) | 0.681 / 0.5454 | **1.25×** |
| `disk.sequential-write` | 559.776 / 447.838 | **1.250×** | (559.776 + 0.524) / 447.838 | **1.25×** |
| `compile.hello-object` | 13.594 / 8.747 | **1.554×** | 13.594 / 8.747 | **1.554×** |

DEV-202(1) ranks D3 as an fsync fix by this forecast. The ready-group
`disk.fsync` estimate moves from 3.215× to about 1.25–1.37×. Create and
unlink remain near 6×, and hello-object and sequential write stay at their
baseline ratios at the precision shown. The ruling estimates about a 2.5%
gain on the 35-row geomean for five PRs and a format change.

**Create and unlink.** The first D2 attribution (`d2attr-20261202`) tied
1.36/2.04 µs per create/unlink to leaf sizing loops. DEV-185 measured gains
from removing them, so D3 takes no second credit. In the second attribution
(`d2replay-main-20261202`), use the disjoint sampled CPU-site buckets for
planning, reservation walks, explicit node copies and application. For create
these add to `3.46 + 6.38 + 0.25 + 7.16 = 17.25` CPU-ms and for unlink to
`3.63 + 6.05 + 1.21 + 7.02 = 17.91` CPU-ms. D2 PR 2 took the parent-attr
walk, so this budget excludes attr lookup. The model credits half of the
named CPU budget as net elapsed savings (`8.625/8.955 ms`), allowing for
continued grant accounting, new append/overlay work and contention with the
worker. This fraction is an assumption to measure. Neutral net savings would
leave both baselines intact. Converting the full direct CPU budget into wall
savings would give 5.76× and 5.64×.

D3 also eliminates foreground materialization/replay of accepted edits onto a
new scratch tree. D2's second profile bounds materialization plus the residual
mount-exclusion spans at 112.90 ms across the entire case. That bound already
mixes refresh, lock scopes and replay; the 99.25 ms of lock acquisition includes
uncontended calls, and the holder run did not produce a split. Adding those
spans to the direct CPU budget would double-count some work. The work in the
unknown allocator/copy callers and the 22,001 system-wide switches is also
unpriced. At current denominators, the gap plan's 1.75× create and 1.74× unlink
(DEV-198) require `256.878 − 1.75 × 41.636 = 184.0 ms` and
`167.502 − 1.74 × 26.501 = 121.4 ms` of savings. Those are program targets.
The two attributions cannot support that wall-time credit. If the remaining
cost needs more than D3, the next profile must split replay/holder waits and
allocator/copy call sites before assigning additional savings.
[Both D2 attributions](phase3-d2-foreground-edits.md)

**Fsync.** S3–S4 in the gap plan attributed the v1 path to about 15 reads, 17
writes and two flushes per call, with 88% idle in the profile. D4 has already
attacked read-back. Use the D2 PR 1 commit counter's `17.45 / 36 = 0.485 ms`
per flush and D2 PR 2's device trace `44.08 / 1121 = 0.039 ms` per write as
proxies. The current paired median leaves `1.753 − 2 × 0.485 = 0.783 ms`
of non-flush time. Charge one flush, one write and a fifth of the old
non-flush budget for staging, queue and wakes, yielding
`0.485 + 0.039 + 0.2 × 0.783 = 0.681 ms`. The retained fraction is a forecast.
Retaining half gives `(0.485 + 0.039 + 0.5 × 0.783) / 0.5454 ≈ 1.68×`.
Using the D2 PR 2 trace for both device costs gives a flush cost of
`18.95 / 32 = 0.592 ms` and a forecast of
`(0.592 + 0.039 + 0.2 × (1.753 − 2 × 0.592)) / 0.5454 ≈ 1.37×`.
The D2 commit counters and the current timing came from different captures.
A future pair must measure the flush/write/wake contributions at the same
head. [S3–S4 and fsync attribution](phase3-gap-plan-20261201.md#diskfsync-403x-261-ms-vs-065-ms-per-call)

**Sequential write.** The timer includes writing 1 GiB and its final sync.
The gap plan's S5 profile attributed 0.644 CPU-s and 669 ms of summed wait
in a 1.33 s write row to copies, allocation, CRC and device work. The pooled
writeback change W1 (merge `0a7248029`) is already in this baseline. The
after-half final-sync median is 73.46 ms inside the 559.78 ms write row.
Without a current split of that
sync, credit zero savings on bulk writeback and its prerequisite fences, and
budget one extra serial log append and flush on the critical path at
`0.039 + 0.485 = 0.524 ms`. This assumes background group appends overlap
the bulk path. If 16 such groups serialized, the charge would be
`16 × 0.524 = 8.38 ms`, giving `568.16 / 447.84 = 1.27×`. DEV-196 recorded
Breenix's median moving just 0.31% between halves while Linux moved −8.27%.
Report Breenix wall time and the split between bulk I/O and log waits
alongside the paired ratio.
[Sequential profile and W1 attribution](phase3-gap-plan-20261201.md#disksequential-write-377x-132-s-vs-035-s-and-disksequential-read-190x-83-ms-vs-44-ms)

**Hello-object.** The rig runs `rustc --emit=obj` with an explicit output
path. The `d2lock-miss-20261202` report records two fsync calls totaling
4.42 ms in a 14.78 ms profiled run, or 2.21 ms per call. The report has
aggregate times only. The output path alone gives no evidence of which
file descriptors were synced, how much dirty data they covered, or how
much sync time overlapped other work. The dedicated `disk.fsync` row
passes exactly one 4 KiB write between calls and measures 1.753 ms per
call on v1. D3's ready-group estimate applies to that workload. Prepared
extents can require a separate home-data flush before the log append and
its flush, and the sync can wait for multiple groups.

Use the paired baseline as the D3 estimate. A 1.38×
ratio would require about `13.594 − 1.38 × 8.747 = 1.52 ms` of net elapsed
savings. To price that scenario, record the file identity, dirty bytes,
groups and prerequisite writes or flushes for each sync, then measure
their contribution to elapsed time on the same head. The 4.42 ms sum
does not establish that contribution.
[Rig command](../../userland/bbench/rig.py#L772)
[Dedicated fsync workload](../../userland/bbench/src/io_work.rs#L119)
[Hello-object attribution](phase3-gap-plan-20261201.md#compilehello-object-199x-174-ms-vs-87-ms)

### Design sources

The audit's R10, R13, R20 and T4–T5 motivate separating admission from
publication. R31 concerns a separate tree-format feature. The design uses
BreenFS's existing ordered COW checkpoint as the replay boundary. The published
log-structured filesystem paper's directory recovery shows why one record
must bind the inode changes to the namespace operation. D3 uses a bounded
intent region and COW trees as permanent storage. [Rosenblum and Ousterhout, §4](https://people.eecs.berkeley.edu/~prabal/teaching/resources/eecs582/rosenblum92lfs.pdf)
