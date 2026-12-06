# BreenFS v2 design

Status: M0 design and the M1 prototype (fsync on the journal), 2026-12-06. Option B of the
storage and memory assessment (ruling DEV-295): format v1 stays the checkpoint format, a
journal region carries logical records between checkpoints, and the namespace and metadata
move into one page cache. The M1 code compiles into the kernel and the simulator behind a
mount feature (`journal_apply::FEATURE`) that no kernel code sets. Numbers are the
simulator's (`tools/breenfs-sim`), judged with the fsync bias correction of 9.1. Iterations
are logged in `iterations.md`; carried findings are in `NOTES.md`.

Contents: 1 overview; 2 format feature and record format; 3 crash contract; 4 replay
reserve; 5 rename and link ordering; 6 checkpoint scheduler; 7 the authoritative namespace;
8 memory interface; 9 calibration; 10 M1 results; 11 deviations; 12 open questions.

## 1. Overview

Today an fsync publishes a whole generation: data and nodes, a flush, the superblock, a
second flush (77.8 KiB and 2 flushes for one 4 KiB append in the simulator, 79 KiB on the
rig). v2 splits durability from publication:

- **fsync** writes one journal entry (the operations since the last entry and the bytes of
  the pages they changed) and issues one flush.
- **Checkpoints** are v1 commits, unchanged on disk, run by the commit worker on its own
  schedule (6). A checkpoint makes the journal's entries redundant and restarts the region.
- **Recovery** picks the newest valid checkpoint as today, then replays the entries that
  apply on top of it and commits the result before the mount is exposed.
- **M2** makes the in-memory namespace authoritative (7): create and unlink update the cache
  and append a record; checkpoints apply the records to the B-trees in sorted batches.

## 2. Format feature and record format

### 2.1 The feature

| Item | Value |
|---|---|
| Incompat bit | `INCOMPAT_JOURNAL = 2` (bit 1; bit 0 `INCOMPAT_BASE` stays required) |
| Superblock fields | `journal_start` at byte 296, `journal_blocks` at 304, `journal_seq` at 312 (u64 LE), present only with the bit; the check for unused bytes starts at 320 instead of 296 |
| Region | One extent of `journal_blocks` blocks, a REF item of kind 4 (`Kind::Journal`, refcount 1, no data CRCs), 1 to 65,536 blocks; M1 uses 2,048 (8 MiB) |
| Space accounting | The region is allocated like any extent, so `free_blocks` excludes it and the checker counts the superblock's reference |

A v1 volume gains the region **in place** at its first writable mount by new code
(`journal_apply::add_region`): one transaction allocates the extent, and one checkpoint
whose superblock sets the bit publishes it. This settles the assessment's week-1 question
(in place, not host-side conversion): the allocation is an ordinary v1 transaction, and the
superblock write is the commit point, so a crash before it leaves a v1 volume with the
extent unallocated. A v1 reader refuses the volume afterwards (an unknown incompat bit),
which is the intended effect of an incompat feature. `breenfs-check` accepts the bit, the
fields and REF kind 4 (`tools/breenfs/src/check/slots.rs`, `walk.rs`).

### 2.2 Entries

An entry is one device write of whole blocks at the region's head:

| Bytes | Field |
|---|---|
| 0..8 | magic `BFSJENT1` |
| 8..12 | CRC-32C of bytes 12 to the end of the entry (header, payload and padding) |
| 12..16 | version (1) |
| 16..32 | filesystem uuid |
| 32..40 | `base`: the checkpoint generation the entry applies on top of |
| 40..48 | `seq`: the entry's sequence number |
| 48..52 | blocks in the entry |
| 52..56 | payload bytes |
| 56..64 | records in the payload |
| 64..72 | id of the root the records apply to |
| 72.. | payload, then padding to a block boundary |

Checkpoint *M*'s superblock names `journal_seq`, the first sequence number that applies to
*M*. Recovery reads entries from the region's start while each one has the magic, the
volume's uuid, `base == M`, `seq ==` the expected next number, a size inside the region and
a matching CRC, and stops at the first entry that fails (the prefix rule). An entry from an
earlier epoch has a different `base` or a lower `seq`, so stale bytes in the region end the
scan rather than apply.

### 2.3 Records

The payload is a sequence of records, each `tag: u8, length: u32, body`. The vocabulary is
D2's `Change` log (vfs.rs), which already describes each namespace change of an open
generation in a form that replays onto another view, plus DATA:

| Tag | Record | Body |
|---|---|---|
| 1 | INODE | ino and the full inode (merged on replay) |
| 2 | TOUCH | ino, atime, mtime, ctime |
| 3 | SNAPSHOT | name, source root, new root id, read-only flag |
| 4-6 | CREATE_ROOT, RENAME_ROOT, DELETE_ROOT | root names and ids |
| 7 | SETATTR | ino and the changed attributes |
| 8 | CREATE | parent, name, the new inode, symlink target |
| 9 | LINK | ino, parent, name |
| 10 | REMOVE | parent, name, expected ino, directory flag |
| 11 | RENAME | source and target parents and names, mode, the victim |
| 12, 13 | TRIM, TRIM_STEP | a truncation and its stepwise extent release |
| 14 | XATTR | ino, name, value or removal |
| 15 | DATA | ino, offset, mtime, ctime, the page's bytes cut at the file size |

Tag values are part of the format. A multi-object operation (a rename across directories,
an overwriting rename, a link) is one record, so no entry can hold half of one. Encoding and
decoding are `journal_apply::Record::{encode, decode}`; replay is `Record::apply`, which
calls the same `Files` methods as `Change::replay`.

## 3. The crash contract

### 3.1 Statement

After a crash, the recovered namespace and file contents are exactly the state after some
prefix of the operation sequence, and that prefix includes each operation that preceded the
return of a successful fsync or sync. A file's data belongs to the prefix only once it is in
an entry (M1) or once its writeback completed and its extent record was appended (M2 and
later, 3.3). Compared with v1, this keeps fsync durability and the rename promise (3.6), and
is weaker in one way: data written without fsync can recover without the bytes whose
writeback had not completed.

### 3.2 Why the prefix holds in M1

1. An entry holds the records of each operation since the previous entry, in operation
   order, and the bytes of each page changed since the previous entry. It is written with
   one call and followed by one flush; fsync returns success only after both complete.
2. Entries are applied in sequence order, and each is applied whole or not at all (its CRC
   covers it whole), so the recovered state is the checkpoint plus a prefix of the entries,
   which is a prefix of the operations.
3. A torn or unflushed last entry fails its CRC or its header and ends the scan. Each entry
   before the last completed flush was written before that flush was issued, so it is on
   the media (virtio-blk FLUSH commits writes that completed before it), and the scan cannot
   end before the last acknowledged fsync's entry.
4. Entries are written only while no checkpoint is in flight and only on top of the durable
   checkpoint (`base == durable generation`), and the region is reused only after the next
   checkpoint is installed (3.5), so no entry needed by the durable checkpoint is
   overwritten.

The simulator's bounded crash suite checks this: 6,449 crash images from 1,245 workloads
recover to an allowed state and pass `breenfs-check --full`, 4,102 of them through a replay
of 4,892 entries in total, and 1,816 are checked against the last acknowledged fsync. Its
negative control (a device that loses its last completed flush) fails 12 of 135 images.

### 3.3 Data ordering

M1 carries small fsyncs' data inside the entry (DATA records, up to 256 KiB per entry): the
data and the records that reference it are one write under one CRC, so the ordering rule is
met by construction and no record references data elsewhere. An fsync whose new data is
larger takes a checkpoint (two flushes).

From M2 on, data larger than the inline limit is written in place to its own extents first.
The rule is then: **a record that references data is appended only after that data's write
completed.** fsync of a file starts its dirty data, waits for the completions (which append
the extent records), writes the entry holding the records up to the current sequence
number, and flushes once.

### 3.4 The unflushed tail

Records written between fsyncs (by the background appender of M2) can reach the media before
data that completed earlier but has not been flushed. Each extent record carries the CRC-32C
of its data blocks, as REF items already do, and the recovery scan ends at the first record
whose entry CRC or data CRC fails.

Argument that the cut cannot fall before the last acknowledged fsync. Let *F* be the last
completed flush and *R* a record in an entry written before *F* was issued. *R*'s data *D*
completed before *R* was submitted (3.3), so *D* completed before *F* was issued and is on
the media after *F*. *R*'s data CRCs therefore match, and so do those of each record before
*R*. A failing record can only be one written after *F* was issued, which is after the last
fsync that *F* acknowledged. Two cases need care:

- Stale bytes that match. Extents are copy-on-write, so *D*'s blocks held other content
  before *D*. A mismatch is detected unless the stale content has the same CRC-32C (chance
  2^-32 per record, the same assurance as the entry CRC), or is identical to *D*, in which
  case applying *R* is correct anyway.
- Reuse of *D*'s blocks. A block freed at generation *G* is reusable only at *G+2* (the reuse
  rule), and a record is replayed only on top of the checkpoint it names, so a replayed
  record cannot name blocks a later checkpoint reallocated.

This extends transactional checksums (OptFS) and is not a published mechanism, so it needs
design review. The published fallback is a flush between data and records (+1 flush per
fsync, about +0.07 ms on the device model and +0.14 ms at the profile's flush cost). M1
does not depend on either: its entries carry their data inline and are flushed before fsync
returns. The simulator measures M1 at one flush per fsync (10).

### 3.5 Ordering rules as types

Following SquirrelFS's method, the rules whose violation loses data are tokens the type
checker enforces (journal.rs):

- `Flushed { through }` is what an fsync returns success on. Only
  `JournalState::complete_append` creates one, and it takes the entry's write and the flush
  after it as completed.
- `Installed` is the only argument `JournalState::restart` accepts (the region is reused
  from its start). Only the install of a durable checkpoint creates one, so the region is not
  overwritten while the durable checkpoint still needs its entries.
- M2 adds `DataComplete` (created by a data write's completion, carrying the extent and its
  CRCs), the only way to build an extent record, and `WritebackDone(ino)`, which an
  overwriting rename's record requires for its source (3.6).

### 3.6 Overwriting rename

A rename that replaces an existing file must not recover as the new name with the source's
data missing. M1 meets this by construction: each entry logs each dirty file's changed
pages, so the source's bytes are in the rename's entry or an earlier one, and a checkpoint
writes data and names together. From M2, the rename record's constructor takes the source's
`WritebackDone`: the rename starts and waits for the source's writeback (a data-write wait,
no flush) before its record is appended.

### 3.7 Region reuse and the checkpoint boundary

At freeze, the open generation's record buffer is cleared and the frozen checkpoint's
superblock is given `journal_seq = next_seq`. While the checkpoint is in flight, fsync takes
the v1 path (it waits for a publication); this is the `frozen` fallback. At install the
journal restarts at block 0 with `base` = the installed generation. A crash after the new
superblock is durable finds the old entries' `base` stale and replays no entry; a crash
before it replays them onto the previous checkpoint.

## 4. The replay reserve

Replaying logical records onto a copy-on-write checkpoint allocates nodes, so recovery
needs free space that the operations it replays already had. D10 stays until this bound is
reviewed and the harness reports its high-water mark against it at M2.

### 4.1 The bound in M1

Let *M* be the durable checkpoint, `free(M)` its free blocks, and *o1..ok* the operations
whose records the journal holds. Records since *M* were recorded in one open
transaction on top of *M* (the region restarts at *M*'s install and the record buffer was
cleared at *M*'s freeze). Each *oi* was admitted with a v1 grant `g(oi)` (design section
2.8): its data blocks, the nodes on its paths not yet copied in this transaction, one split
per level, and the space-tree nodes for its space-item changes. Admission keeps the open
transaction's outstanding grants within the free space the installed checkpoint leaves.

Claim: replaying any prefix *o1..oj* onto *M* allocates at most `g(o1) + ... + g(oj)`
blocks, which fits in `free(M)`.

1. Replay applies the same operations in the same order to the same starting tree, as one
   transaction. The node contents after each operation depend on the keys, not on whether
   a node was freshly copied or edited in place, so each operation sees the same logical
   tree it saw when admitted, and its splits are the same.
2. Copy-on-write copies a node at most once per transaction. An operation's allocation in
   replay is therefore at most its admitted paths' nodes not yet copied, its splits and its
   space-tree changes: at most `g(oi)`, because replay's set of already-copied nodes is the
   original transaction's for the same prefix.
3. DATA records allocate data extents for the pages they carry, at most the data blocks the
   writes reserved; contiguous pages can share an extent, which only lowers the count.
4. Frees in the replay transaction enter PENDING and are not reused within it (reuse rule),
   so the bound needs no credit for frees.
5. Orphan reclaim in the replay commit is funded as today (global reserve and D10's
   recovery certificates); M1 does not change it.

### 4.2 The bound without pricing walks (M2)

M2 retires the per-operation pricing walks. Admission instead adds a per-operation-type
constant `c(type)`, computed once per checkpoint from the tree heights: for each tree the
type touches, `(h + 2)` node copies per changed key (the path, plus one level of growth),
one split per level, and the space-tree allowance per allocated node or extent from 2.8.
The bound in 4.1 holds with `c` in place of `g` provided the heights stay within `h + 1`
during the epoch, and the scheduler enforces that: it checkpoints before the items added
since *M* could raise any tree by a level (6, trigger T2). A batch costs no more than the
sum of its operations' standalone costs, by 4.1 steps 1 and 2.

### 4.3 ENOSPC worked cases

| Case | What happens | Result |
|---|---|---|
| Small files fsynced to ENOSPC (simulator `fsync-fill`, 64 MiB volume) | 8,363 files of 4 KiB acknowledged, each through one journal entry (0 fallbacks); the 8,364th file's write refused with ENOSPC at 4,666 free blocks (admission is worst-case) | Crash at the last journal-only flush: replay applies 1 entry, free blocks 4,666 -> 4,601 (65 used), 8,363 files recovered. Torn last entry: its CRC fails, 8,362 required files recovered. Both images pass `breenfs-check` and take a 1 MiB file after unlinks |
| Large write at ENOSPC (`data-fill`) | The fsync's data exceeds the inline limit, so it takes a checkpoint (v1 path) | Unchanged from v1; passes |
| Unlink at full | Unlink is funded from the global reserve (2.8); its record's replay allocates its path copies within that grant | Covered by 4.1: the reserve is part of `free(M)` and the grant is counted |
| Region full | The entry does not fit: fsync takes a checkpoint and requests one (`region-full` fallback) | No replay need beyond a checkpoint |
| Many entries pending at ENOSPC | Bounded by T1-T3 (6); near full, the reservation trigger checkpoints after most operations (about 950 checkpoints in the fill above), so the replay need at a crash stays small | Measured high-water: 65 blocks against 4,666 free |

The fill's refusal at 28% free is the cost of worst-case admission, unchanged from v1 (the
v1 file fill also stops at 8,364 files). Narrowing it is M2 work (4.2's constants are per
type, so they can be tighter than a walk's worst case only with the height trigger).

## 5. Rename and link ordering across directories

- **One global sequence.** Records of the mount's directories share one sequence, and the recovered
  state is a prefix of that sequence, so a rename across directories cannot recover as
  removed from the source and absent from the target, or as present in both.
- **One record per operation.** A rename names both parents and both names, the replaced
  victim if any, and the mode; replay re-runs `Files::rename`, which updates both
  directories, the moved directory's parent link and the victim's link count in one
  transaction. Link is one record (inode and new name), and so is remove.
- **Preconditions re-checked.** Replay applies each record to the state the original saw, so
  the original's checks (the target exists or not, a directory is not moved under itself,
  the expected inode) hold. A record whose apply fails ends recovery with EIO rather than
  applying the rest out of order.
- **Link counts.** An inode's link count is changed by the record that changes its names, so
  no prefix holds a name whose inode has a lower count than its names. An unlinked inode
  that was still open is an orphan in the replayed checkpoint and is reclaimed by recovery.
- **Ordering with data.** 3.6 (overwriting rename) and 3.3 (extent records after data).

## 6. The checkpoint scheduler

A checkpoint is a v1 commit run by the commit worker. fsync does not start one in M1 except
through a fallback (4.3, 10). Triggers:

| Trigger | Condition | State in M1 |
|---|---|---|
| T1 region | Used plus pending region blocks reach half the region | Implemented (`wants_checkpoint`, `CHECKPOINT_AT_PERMILLE = 500`) |
| T2 reservation and height | The open generation's grants reach half of free space; from M2 also the item count that could raise a tree's height by one (4.2) | v1's trigger unchanged |
| T3 memory | The mount's pinned dirty metadata pages plus its record buffer exceed its share of dirtyable memory, or a reclaim callback (8.4) finds the journal's pinned pages are what it needs | Designed; M2 (the record buffer has no byte trigger in M1) |
| T4 age | The worker's deadline pass, which bounds replay length and the window of unsynced work | v1's deadline pass unchanged |
| T5 explicit | sync, unmount, snapshot creation, freeze | Unchanged |

Rules:

- **Count only the open generation (#3588).** A frozen generation's grants are not counted
  toward the next checkpoint, and an install does not by itself freeze the next generation.
  With both N's and N+1's grants compared with half of free space, N's alone usually crossed
  the line, and up to 7 commits cascaded in one bbench round.
- **Checkpoints run in the background.** Their preparation (reap, space-tree apply, writes)
  runs in the worker without the mount lock, as v1's preparation does. A finding from the
  A/B (iteration 6): with fsync no longer committing, the orphans that earlier rows left are
  reaped by the next checkpoint, so sequential-write's first checkpoint grew from 6.9 to
  13.7 ms of `commit/prepare-reap`. The work is not new, but it should be run by T4 while
  the mount is idle rather than inside a foreground-waited checkpoint.
- **Near full, T2 dominates.** In the ENOSPC fill, about 950 checkpoints ran for 8,363
  fsyncs. That keeps the replay need small but costs two flushes each; M2's per-type
  constants (4.2) are what reduce it.
- **fsync during a checkpoint.** M1 waits (the `frozen` fallback). M2 lets entries continue:
  records carry sequence numbers, a checkpoint's superblock names the first sequence it does
  not contain, and recovery from any checkpoint replays entries whose records are at or
  after that number. The region is then reused only past the oldest sequence the durable
  checkpoint still needs (open question 3).

## 7. The authoritative namespace (M2)

Today's path cache is dropped on each mutation and install (70,000 invalidations in the
simulator's small-files rows), and each create or unlink plans and edits B-trees under the
mount lock. M2 replaces both.

- **Directory index.** Each cached directory holds a map from name to (ino, kind) and a
  complete flag. A lookup of a complete directory that misses is a negative result without a
  tree read; incomplete directories fill from the tree on a miss and cache negative entries.
- **Inode table.** Cached inodes carry attributes and the extent map (which also removes
  mmap population's metadata pass, M3).
- **Mutations.** create, unlink, rename, link and setattr check and update the cache under
  per-directory locks, append a record to the record buffer with a sequence number, and
  return. Space is admitted with 4.2's constants. No B-tree is planned or edited in the
  foreground, so the edit pools #3590 tuned disappear.
- **Checkpoints apply records.** At freeze the record buffer up to sequence *S* is taken
  whole; the worker sorts its key changes by tree and key and applies them in one pass per
  leaf (sorted batched apply), then commits. The cache is not touched by the apply.
- **Install changes locations, not names.** A checkpoint install invalidates no entry of the
  namespace cache, and the D2 frozen-generation replay under the mount lock goes away: the
  open generation's state is the cache plus the records after *S*.
- **Reclaim.** Clean directories and inodes (no record after the durable checkpoint) are
  evictable through the namespace shrinker (8.4); dirty ones stay pinned until a checkpoint
  makes them clean, and T3 asks for that checkpoint.
- **D8.** The front end reuses D8's idea of crediting space at admission and settling at
  apply, without its overlay; D8's code is removed at M4.

What limits each M2 target is in 10.2.

## 8. Memory interface (FS and memory sub-lanes)

The contract between the FS sub-lane and the memory sub-lane. Names are the proposed Rust
API; the memory sub-lane owns the implementation.

### 8.1 Metadata address space

One address space per mount, indexed by node address (block number), backed by the unified
page cache. Nodes are **four pages**, not one order-2 block: a node is read and written as
one 16 KiB request with four segments, and its CRC is computed over the four pages in order.

```rust
pub trait MetaSpace {
    /// The node's four pages, read and CRC-checked if absent, pinned while the handle lives.
    fn node(&self, addr: u64) -> Result<NodeRef, MetaError>;
    /// Four fresh pages for a copy-on-write copy at `addr`, pinned and dirty for `generation`.
    fn new_node(&self, addr: u64, generation: u64) -> Result<NodeMut, MetaError>;
}
pub struct NodeRef { /* [PageRef; 4] and the decoded form, if built */ }
```

The decoded node hangs off the first page and is dropped with it, so there is one cache and
one accounting instead of today's three (buffer cache, decoded-node cache, page cache).

### 8.2 Pinning

A `NodeRef` or `NodeMut` pins its pages: they are not reclaimed and not migrated while the
handle lives. Handles are short-lived (one operation or one apply step). Dirty metadata pages
are pinned from `new_node` until the checkpoint that writes them is installed. Data pages
under writeback are stable (W1b): not modified until their write completes.

### 8.3 Dirty tracking and writeback hooks

- Each dirty metadata page is tagged with the checkpoint generation that wrote it and listed
  on that generation's dirty list, so a checkpoint submits O(dirty) pages rather than
  scanning the cache (9.2 is the defect this removes).
- The page cache's flusher does not write a metadata page on its own; only the checkpoint does,
  through `checkpoint_writeback(generation, pages)`, because node writes are ordered by the
  checkpoint protocol.
- Data writeback is the page cache's, with a completion hook `data_complete(ino, range,
  extent, crcs) -> DataComplete` that the FS turns into an extent record (3.3). Writeback
  computes CRC-32C at write time.
- The dirty limit (dirtyable / 5, already in code) counts data and metadata dirty pages
  together.

### 8.4 Reclaim callbacks

```rust
pub trait Shrinker {
    /// Objects this cache could free now (clean and unpinned).
    fn count(&self) -> usize;
    /// Free up to `n` objects; returns how many were freed.
    fn scan(&self, n: usize) -> usize;
}
```

Registered by the FS: the namespace cache (clean directories and inodes), the decoded-node
cache (decoded forms of clean pages), and the journal, whose `scan` requests a checkpoint
(T3) and frees no page at once: its pinned pages become clean and reclaimable when the
checkpoint installs. One LRU covers data and metadata pages; page-cache frames are movable,
and compaction migrates clean unpinned pages.

## 9. Calibration

### 9.1 Correcting fsync's bias

At main the simulator's fsync is 0.561 ms against the rig's 0.745 ms (-24.7%,
calibration.json). Two corrections, applied to the simulator's M1 value of 0.103 ms:

- **Multiplicative** (the miss scales with fsync's work): 0.103 x 0.745 / 0.561 = 0.137 ms.
- **Additive** (the miss is guest CPU per fsync that the host does not execute, and does not
  shrink when the commit goes away): 0.103 + (0.745 - 0.561) = 0.287 ms.

The additive figure is the bound used for judging, since most of the missing time is
per-lock and per-syscall guest work that the journal does not remove. A third correction
covers the device model: the simulator's flush after small writes is fitted below the
profile's (about 104 us against 137 us), so 0.287 + 0.033 = 0.320 ms is the worst case. Each
is below the 0.37 ms target and the 0.55 ms kill line.

### 9.2 The simulator's fsync growth across rounds (DEV-296 b)

The growth is a filesystem cause. With device work flat per fsync (78 KiB, 403 us of device
time), `commit/write-cached` CPU grew 50 -> 150 us per commit over 6 reduced rounds (+20 us
per round). The buffer cache's commit group (`submit_admitted`, kernel/src/block/cache.rs)
scans each cached sector buffer of the device twice per commit, so commit CPU grows with the
cache. The variant `variants/cache-dirty-list.patch` (the group keeps a list of its staged
blocks) holds fsync at +0.7% over 6 rounds (from +18%). v2 removes the cause twice over: the
journal's fsync issues no commit (fsync is 0.103 ms in each of 21 full-scale aging rounds),
and checkpoints submit from per-generation dirty lists (8.3). A fix for v1 on main is a
separate small PR.

### 9.3 Constants before M2 numbers (DEV-296 c)

Not done in this round, because no M2 number is reported. The plan is three constants, each
with one physical meaning, fitted once from the rig profile and then frozen: guest cost per
lock acquire and release (with its interrupt and preemption bookkeeping), guest cost per
syscall entry and exit (including user-pointer checks), and cost per 4 KiB page copied
between user and kernel; plus the grant backlog of a warmed mount, built by the aging
precondition rather than fitted. calibration.json's verdict is regenerated by the gate, not
edited.

## 10. M1 results

### 10.1 Against the M1 targets

Simulator, journal feature on, branch head (iterations 5-9):

| Target | Result |
|---|---|
| fsync <= 0.37 ms (kill > 0.55 ms) | 0.103 ms simulated; 0.137-0.320 ms corrected (9.1); 0.103 ms in each of 21 aging rounds |
| 1 flush per fsync | 1 (32 flushes for 32 fsyncs); 0 commits in the fsync row |
| <= 12 KiB written per 4 KiB fsync | 8 KiB in 1 write call (a 2-block entry: 72-byte header, records, 4 KiB of data) |
| Bounded crash suite passes, with the journal's crash points | 6,449 images, 0 failures; 4,102 replays; negative control fails 12/135 |
| ENOSPC respects the replay reserve | 3 of 3 cases pass, including `fsync-fill` (4.3); replay used 65 of 4,666 free blocks |
| Fault sites | 7 of 7, including the new `journal-append` (the entry write fails: fsync returns EIO and the mount latches) |

Journal off, the same tree measures as main (fsync 0.556 ms), so the feature switch is the
only behavioural change.

### 10.2 What limits the M2 targets

M2 was not built in this round. From the simulator's phase costs at this head (fresh,
before the 9.3 constants, so the absolute values are not trusted):

- **create** (target 4.9 us; simulated 12.6-16.3 us): the B-tree plan and edit under the
  mount lock and the spare-node growth #3590 measured (about 1.2 us of the plan) go away
  with 7's front end. What remains is the path walk (3.48 us on the rig, the memory
  sub-lane's J work), the open, write and close syscalls, and the record append.
- **unlink** (target 3.2 us; simulated 11.0-17.6 us): the same plan and edit removal, plus
  orphan bookkeeping moving to the checkpoint. The path walk alone is 3.47 us on the rig,
  above the target, so the target needs J's work too (the assessment's "below about 5.5 us
  needs J").
- **stat** (target 0.62 us; simulated 0.64-0.94 us, rig 1.56 us): the path-cache hit path
  (1.155 us on the rig) is the limit; an authoritative cache that installs do not invalidate
  removes the misses, and J's hit-path work sets the floor. The simulator under-counts guest
  per-lock and syscall-entry cost here (9.3), so stat is the row the constants matter most
  for.

## 11. Deviations from the brief

- Small fsyncs carry their data inside the entry (DATA records, up to 256 KiB), so the
  data-before-record ordering and the CRC-checked tail apply only from M2, when larger data
  is written in place; M1 serves larger fsyncs with a checkpoint.
- The record vocabulary is D2's `Change` log plus DATA, rather than a new record set, so
  replay reuses `Files` methods that the host tests already cover.
- An M1 entry logs each dirty file's changed pages, not only the fsynced file's, which
  is a stronger contract than per-file fsync and meets the overwriting-rename rule by
  construction; its cost is that an fsync can carry unrelated files' bytes (bounded by the
  256 KiB inline limit, beyond which it checkpoints).
- fsync's journal write runs under the mount lock in M1; group commit (several fsyncs
  sharing one entry and one flush) is M2 work.
- Read-only mounts do not replay the journal in M1; they read the checkpoint, which is a
  prefix (older) state. A writable mount replays.
- M1 falls back to a checkpoint for mapped dirty pages, during a checkpoint in flight, for
  pending deferred timestamps, for staging and default-tree mounts, and beyond 256 KiB of
  data; the simulator counts fallbacks per reason (`journal::fallback`), and the bbench rows
  and the ENOSPC fill take 0 fallbacks.
- The checkpoint rewrites the logged data into extents, so data is written twice (once in
  the entry, once at checkpoint); for small fsyncs the entry is the latency path and the
  checkpoint's write is amortized across many operations.
- M2 was not started; 10.2 reports what limits each of its targets instead.

## 12. Open questions for design review

1. **The CRC-checked tail (3.4).** Accept the argument for M2's out-of-line data, or take
   the published second flush (+0.07 to +0.14 ms per fsync)? M1 needs neither.
2. **Inline data limit.** 256 KiB per entry keeps fsync at one write; a larger limit trades
   region space and double writes for fewer checkpoint fallbacks. Measure on the compile
   rows before choosing.
3. **Sequence-addressed region reuse (6).** Letting fsync continue during a checkpoint
   needs records addressed by sequence and the superblock naming the first sequence it does
   not contain. That is a format change to the feature (records' sequence numbers and the
   reuse rule), better made before M4 freezes the format.
4. **Read-only replay.** Replay into a memory-only view on a read-only mount (no commit), or
   keep read-only mounts at the checkpoint?
5. **Region size.** 8 MiB per volume regardless of size; scale with the volume (bounded) or
   with memory?
6. **Height trigger constants (4.2).** The item counts that bound growth to one level need
   the minimum fill of a split node; confirm from btree.rs before D10 is retired.
