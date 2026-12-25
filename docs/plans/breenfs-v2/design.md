# BreenFS v2 design

Status: M0 design and the M1 prototype (fsync on the journal), with the DEV-297(3) review
fixes (10.3), 2026-12-06. Option B of the storage and memory assessment (ruling DEV-295):
format v1 stays the checkpoint format, a journal region carries logical records between
checkpoints, and the namespace and metadata move into one page cache.

On main (ruling DEV-299(3a)): the journal (M1, group commit 3.8, per-file entries 3.9,
sequence-addressed records 3.7, 5a's CRC-checked tail and out-of-line data 3.3-3.4, and the
one-mount rule of 2.1) is on by default: `journal_apply::FEATURE` starts set in the kernel and
in the simulator (`BREENFS_SIM_JOURNAL=0` turns it off there). The front end of 7.1 is not on
main; it stays in draft #3594 with its sections here kept as the design record. Sections that
describe the rig check's build-time switch (`BREENIX_BREENFS_JOURNAL=1`) describe the draft at
that time; main has no such switch. Numbers are the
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
| Superblock fields | `journal_start` at byte 296, `journal_blocks` at 304, `journal_seq` at 312, and from M2 `journal_head` at 320 and `journal_record` at 328 (u64 LE), present only with the bit; the check for unused bytes starts at 336 instead of 296 |
| Region | One extent of `journal_blocks` blocks, a REF item of kind 4 (`Kind::Journal`, refcount 1, no data CRCs), 1 to 65,536 blocks; M1 uses 2,048 (8 MiB) |
| Space accounting | The region is allocated like any extent, so `free_blocks` excludes it and the checker counts the superblock's reference |

<!-- claim-lint:ok: host test scrub_passes_the_journal_region in tools/breenfs-host-tests/src/recovery_step.rs (the region adds 0 bad nodes); simulator ENOSPC case no-region, 1 of 1 passing (iteration 14) -->
A newly formatted volume can publish the region in generation 1. Under DEV-302(3), a v1
volume only gains it **in place** through the offline `breenfs-convert IMAGE` command
(`journal_apply::add_region`). One transaction allocates the extent, clears its blocks and
publishes a checkpoint with the new bit. A crash before publication leaves a v1 volume with
the extent unallocated. If no contiguous run fits, the command refuses before any write
(the simulator's `no-region` case). See the
[format's compatibility notes](../../fs/breenfs-format.md#29-limits-features-and-versions)
for the effect of mounting with a pre-#3604 kernel. The checker and kernel both require
in-bounds journal fields and the exact kind-4 REF before selecting a journalled checkpoint.
The scrubber accounts for the allocation without reading the journal entries, which carry
their own CRCs.

### 2.2 Entries

The region is a ring (3.7). An entry is one device write of whole blocks at the ring's head;
an entry does not wrap, so one that does not fit before the region's end starts the next lap at
block 0. Positions are virtual block counts that only grow; a position's block is its
remainder by the region's length.

| Bytes | Field |
|---|---|
| 0..8 | magic `BFSJENT1` |
| 8..12 | CRC-32C of bytes 12 to the end of the entry (header, payload and padding) |
| 12..16 | version (1) |
| 16..32 | filesystem uuid |
| 32..40 | `first_record`: the record number of the entry's first namespace record (M2; M1 wrote the checkpoint generation here) |
| 40..48 | `seq`: the entry's sequence number |
| 48..52 | blocks in the entry (u32) |
| 52..56 | payload bytes (u32) |
| 56..60 | records in the payload (u32); replay fails with EIO if the payload decodes to a different count |
| 60..64 | DATA records among them (u32), which follow the namespace records (M2; reserved as 0 in M1) |
| 64..72 | id of the root the records apply to |
| 72.. | payload, then padding to a block boundary |

Each namespace record has a record number; an entry's namespace records are numbered from
`first_record` on, and DATA records are not numbered. Checkpoint *M*'s superblock names where its
entries start: `journal_head` (the virtual position), `journal_seq` (that entry's number) and
`journal_record` (the first record number *M* does not contain). Recovery reads entries from
`journal_head` while each one has the magic, the volume's uuid, `seq ==` the expected next
number, a size inside the region, a record number that continues the previous entry's (the
first entry's may start before `journal_record`, as it can hold records *M* contains) and a
matching CRC; the entry is at the expected position or, when it would not have fitted before
the region's end, at the next lap's start. The scan stops at the first entry that fails (the
prefix rule) and reads at most one region's length. Replay skips the leading namespace records
numbered below `journal_record`. A stale entry has a lower `seq` or breaks the record
numbering, so stale bytes end the scan rather than apply.

### 2.3 Records

The payload is a sequence of records, each `tag: u8, length: u32, body`. The vocabulary is
D2's `Change` log (vfs.rs), which already describes each namespace change of an open
generation in a form that replays onto another view, plus DATA. Field encodings: integers
little-endian; a time is seconds (i64) then nanoseconds (u32); a name, target or value is a
u32 length then its bytes; an optional field is a u8 flag (0 absent, 1 present) then the
field; an inode is its 128-byte on-disk encoding.

| Tag | Record | Body, in order |
|---|---|---|
| 1 | INODE | ino (u64), the inode before and after the change; replay sets the fields that differ |
| 2 | TOUCH | ino, atime, mtime, ctime |
| 3 | SNAPSHOT | name, read-only flag (u8), the id the snapshot received (u64); replay checks the id |
| 4 | CREATE_ROOT | name, time, the id the root received; replay checks the id |
| 5 | RENAME_ROOT | old name, new name |
| 6 | DELETE_ROOT | name |
| 7 | SETATTR | ino, optional mode, uid, gid (u32 each), optional atime and mtime, the operation's time |
| 8 | CREATE | parent ino, name, the new inode, optional symlink target, time, the ino it received; replay checks the ino |
| 9 | LINK | ino, parent ino, name, time |
| 10 | REMOVE | parent ino, name, directory flag (u8), time |
| 11 | RENAME | source parent ino, source name, target parent ino, target name, time |
| 12 | TRIM | ino, new size (u64) |
| 13 | TRIM_STEP | ino |
| 14 | XATTR | ino, name, optional value (absent: removal), time |
| 15 | DATA | ino, byte offset (u64, page-aligned), mtime, ctime, the page's bytes cut at the file size |

<!-- claim-lint:ok: checked in vfs.rs rename, which returns EINVAL for RenameMode::Exchange before any record; the full crash set with the journal recovers 2,362 of 2,362 rename cases (iteration 19) -->
Tag values and these layouts are part of the format. A multi-object operation (a rename
across directories, an overwriting rename, a link) is one record, so no entry can hold half of
one. RENAME carries no mode: an exchange is refused with EINVAL and a no-replace rename is
checked before its record exists, so every recorded rename is a plain replacing rename, and
its victim is whatever the target name holds in the state replay reaches, which is the state
the original saw. Encoding and decoding are `journal_apply::Record::{encode, decode}`; replay
is `Record::apply`, which calls the same `Files` methods as `Change::replay`.

## 3. The crash contract

### 3.1 Statement

After a crash, the recovered namespace and file contents are exactly the state after some
prefix of the operation sequence, and that prefix includes each operation that preceded the
return of a successful fsync or sync. A file's data belongs to the prefix only once it is in
an entry (M1) or once its writeback completed and its extent record was appended (M2 and
later, 3.3). Compared with v1, this keeps fsync durability and the rename promise (3.6), and
is weaker in one way: data written without fsync can recover without the bytes whose
writeback had not completed.

<!-- claim-lint:ok: simulator ENOSPC case read-only-replay, 1 of 1 passing with 0 device writes and 0 flushes (iteration 17); full crash set with the journal, 6,449 of 6,449 images (iteration 19) -->
The promise holds on every mount after the crash, read-only ones included. A writable
mount replays the journal and commits the result before it is exposed (3.2). A read-only
mount, when no writable mount of the device is live, replays the same entries into memory:
the replay commits into a RAM overlay of the device (`journal_apply::MemoryOverlay`) and the
mount reads that view, so nothing is written to the media. The overlay reads the base
checkpoint's blocks through to the device, so the mount pins that generation on the device
while it lives, and a writer that mounts later cannot reuse those blocks.

Beside a live writer, a read-only mount reads checkpoints, as v1's readers do, and no reader
replays, or misses, the writer's entries (DEV-356(4)(ii), which replaces DEV-298(3f)'s
refusal; the filesystem suite's `mmap-msync`, `commit-without-fsync` and
`readonly-snapshot-frozen` read a writer's committed state through such a mount). The
constructor is counted on the device (`DeviceMounts::beside_readers`) before it reads a
superblock, then asks the writer to publish its entries as a checkpoint and reads the
superblock again. While any such reader is live, the writer's fsync takes a checkpoint
instead of an entry (fallback `readers`). A writer that cannot be asked (its mount is being
dropped) still gets the old EBUSY. The simulator's `read-only-replay` case and the host test
`journal_space::a_read_only_mount_beside_the_writer_reads_its_fsynced_state` check it.

Space is counted in checkpoints: FREE, the PENDING census and the open generation's grants.
statfs and the `/proc/breenix/filesystems` row therefore publish the journal's entries as a
checkpoint before they count, so what they report after an acknowledged fsync equals what a
clean remount of the same durable state reports (DEV-356(4)(i); host test
`journal_space::space_reported_after_a_journalled_fsync_equals_a_clean_remount`). A row
whose publication was refused says `journal_unpublished=1`.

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
4. The ring is reused only behind the durable checkpoint's `journal_head` (3.7), and only an
   install's witness moves that tail (3.5), so no entry needed by the durable checkpoint is
   overwritten. (M1 wrote entries only while no checkpoint was in flight; M2 writes them
   during a checkpoint, 3.7.)
   <!-- claim-lint:ok: simulator fault site journal-scan, 1 of 1 passing (iteration 14) -->
5. Only a header or CRC failure ends the prefix. A refused allocation while scanning (an
   entry's buffer can be as large as the region) fails recovery with ENOMEM, so the mount can
   be retried. It never ends the log early. Ending early would commit M+1 with a `journal_seq`
   that strands the remaining entries, acknowledged ones included (review Minor 3; the
   simulator's `journal-scan` fault site).
6. Recovery order on a writable mount: choose *M*; decide writability on *M* before any
   write (D10, DEV-225(4a)); repair slots; replay any existing journal and commit M+1;
   then price the cleanup service's recovery certificate on the checkpoint just committed,
   and run it from there. A certificate priced on *M* would be refused as stale once M+1
   exists (review Minor 2; host test `single_root_recovery_certifies_after_the_journal_replay`,
   a below-R0 single-ROOT cut with one entry, which failed to mount before).

The simulator's bounded crash suite checks this: 6,449 crash images from 1,245 workloads
recover to an allowed state and pass `breenfs-check --full`, 4,102 of them through a replay
of 4,892 entries in total (9 superseded DATA records skipped), and 1,816 are checked against
the last acknowledged fsync. Its negative control (a device that loses its last completed
flush) fails 12 of 135 images.

### 3.3 Data ordering

M1 carries small fsyncs' data inside the entry (DATA records, up to 256 KiB per entry): the
data and the records that reference it are one write under one CRC, so the ordering rule is
met by construction and no record references data elsewhere. An fsync whose new data is
larger takes a checkpoint (two flushes).

From M2 on (5a), an entry whose data is larger than the inline limit, up to 2 MiB
(`OUT_OF_LINE_MAX`), writes each logged page as one block of the entry's *run area*: ring
blocks reserved after the entry's own blocks in the same slot. The entry header is version 2
(`own` blocks for the header and records, `blocks` for the slot including the run area), and
each page's record is a DATA_REF carrying the file, offset, length, the run-area block
index and the CRC-32C of that zero-padded block. The rule is: **a record that references
data is submitted only after that data's write completed.** `JournalState::write` writes the
run area, waits for its completion, writes the entry, and flushes once. Recovery reads the
entry's own blocks, checks its CRC, then reads each DATA_REF block and checks its CRC; a
missing or stale block ends the scan there (`ScanEnd::Data`), as a torn entry does. Above
2 MiB an fsync checkpoints, as M1 did above 256 KiB.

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

5a keeps one flush (DEV-298(3b) result). Its data lives in the ring's run area, not in file
extents, so the stale content a missing block can show is an earlier lap's ring block, which
the per-block CRC rejects as it rejects stale extent content. The crash checker's extended
mode (iteration 40) found 0 failures over the full set, 10,216 images with the journal on,
including 84 entries with run areas (8,439 run blocks) and 1,552 recoveries whose scan ended
at a missing run block. Its negative control (the scan ignoring DATA_REF CRCs, over a ring
filled with stale bytes) fails 9 of 196 small-set images, so the mode reaches the case.
`journal::DATA_FLUSH` is the published fallback, kept off.

### 3.5 Ordering rules as types

Following SquirrelFS's method, the rules whose violation loses data are tokens the type
checker enforces. Each token's field is private to the module that creates it, so code
elsewhere cannot build one:

- `journal::Flushed` is what an fsync's journal path succeeds on: `journal_sync` returns
  `Result<Flushed, Errno>`, and the fsync turns it into success only by consuming it
  (`Flushed::acknowledge`). `JournalState::append` creates one, after its own call that
  writes the entry and its own flush both returned; on a failure it returns the error and
  leaves the head, the sequence number and the counters as they were. The fsync with no new
  records to write gets one from `JournalState::flushed`, which is sound because `next_seq`
  advances only in `append`, after the flush.
- `commit::Installed` is the only argument `JournalState::retire` accepts (the ring's tail
  moves to the installed checkpoint's `journal_head`). Only `Committer::install`, which runs
  after the checkpoint's superblock and the flush after it completed, creates one, so the
  region is not overwritten while the durable checkpoint still needs its entries.
- From M2 the entry's write leaves the mount lock (3.8). `JournalState::reserve` returns a
  `Slot` and refuses while one is in flight; `JournalState::write` returns a `Written` only
  after the slot's write and the flush after it returned; `JournalState::complete` turns a
  `Written` into the `Flushed` witness. Each token's fields are private to journal.rs.
  <!-- claim-lint:ok: full crash set with the journal: 6,449 of 6,449 images recover, replaying 4,892 entries (iteration 19); a change missing from the records would lose state at replay -->
- The M1 head carried a `tainted` flag that no code set. It is removed: every change of the
  open generation is either a record or, if its encoding is refused, marks the record buffer
  `refused`, which sends fsync to a checkpoint until the next install.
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

### 3.7 Region reuse and the checkpoint boundary (M2: sequence-addressed records)

M1 cleared the record buffer at each freeze, gave the frozen checkpoint `journal_seq =
next_seq`, sent fsync to the v1 path while a checkpoint was in flight (the `frozen`
fallback) and restarted the region at block 0 at each install. M2 (DEV-297(5b)) replaces this:

- **Freeze.** Checkpoint *N*'s superblock gets `journal_record` = the next record number,
  `journal_seq` = the next entry number and `journal_head` = the ring's head. The record
  buffer is kept: its records go in the next entry, which is the first that recovery from
  *N* reads, and that recovery skips the ones *N* contains. *N*'s dirty pages that no entry
  holds are marked for the next entry too.
- **fsync while N is frozen** writes an entry as at any other time. The entry holds the
  records since the last entry (some of them in *N*) and the bytes of *N*'s unlogged pages
  followed by the open generation's, so a later version of a page supersedes *N*'s at replay
  (4.1). If *N* does not install, recovery from *N-1* reads the entries from *N-1*'s head,
  which include this one whole; if *N* installs, recovery from *N* starts at this entry and
  skips the records *N* holds. Host test
  `journal_fsync_during_a_frozen_checkpoint_survives_either_install_outcome` pauses a
  checkpoint between freeze and install, fsyncs, and recovers images taken before the
  install, after it, and after the next entry. At the M1 head the fsync waited for the
  install (the test's 5-second bound).
- **Install.** The ring's tail moves to *N*'s `journal_head` (`retire`, keyed by
  `Installed`), and the buffered records *N* contains are dropped if no entry took them.
- **Refused encodings.** A refused record encoding leaves a gap in the buffer. The next freeze
  drops the buffer and records the gap's end; entries resume once a checkpoint containing
  the gap is durable (the `records-failed` fallback until then), so no entry is ever
  replayed across a gap.
- **Space.** An entry fits when its end, placed with the wrap rule, is within one region's
  length of the tail. T1 (6) asks for a checkpoint when head minus tail reaches half the
  region. A full ring is the `region-full` fallback, as in M1.

### 3.8 Group commit (M2)

DEV-297(5d): fsync's journal write leaves the mount lock. `journal_sync` builds the payload,
encodes the entry and reserves its slot under the lock, takes the record buffer and marks the
pages logged, then writes and flushes the entry without the lock and takes the lock again
only to complete the slot. One entry is in flight at a time: an fsync that finds one waits on
the mount's waiter signal and then writes the next entry, which holds the changes made
meanwhile, so the fsyncs that arrive during one entry's write share the next entry and its
flush. Keeping one entry in flight also keeps the ordering argument of 3.2: an entry's flush
is issued after the earlier entries' writes completed. A failed write or flush fails the
mount (the records it held are no longer pending), as in M1.

The simulator measures the mount-lock hold: in the fsync case 4.9 us per fsync, against
105.8 us in M1, whose entry write and flush ran under the lock. fsync's own latency is
unchanged (0.103 ms), since the bbench rows run one thread.

### 3.9 Per-file entries (M2, on with the journal)

DEV-297(5c) asks that fsync log only the fsynced file's pages and the namespace records it
depends on. `journal_apply::PER_FILE` (on by default; `BREENFS_SIM_PER_FILE=0` in the simulator gives
M1's entries) implements the data half: the entry still takes the whole record
buffer, but carries DATA only for the fsynced file and for each file a buffered RENAME moved
(3.6). Other files' pages stay unlogged and reach the media at the next checkpoint or in the
entry of their own fsync.

Measured in the simulator's fsync case, journal on, with `BREENFS_SIM_FSYNC_WRITERS=K` (K
other files each take a 4 KiB write before each fsync; one thread):

| K | Entry contents | Bytes written per fsync | fsync |
|---|---|---|---|
| 0 | each dirty file (M1 rule) | 8,192 | 0.103 ms |
| 0 | per file | 8,192 | 0.103 ms |
| 8 | each dirty file (M1 rule) | 41,088 | 0.119 ms |
| 8 | per file | 8,320 | 0.103 ms |

With per-file entries the full crash set fails 274 of 6,509 images, all on the checker's
whole-state prefix rule (`allowed`); with them off it passes. Each failure listed has a write
to another file that was not fsynced before the fsynced operation, in two families:

- **Size without bytes.** `Append("a", 4096), Fsync("d/x")`: the append's size change is a
  namespace record and goes in the entry, its page does not, so `a` recovers at the new size
  without the appended bytes. Truncate grows the same way.
- **Order.** `Overwrite("a", 1000, 3000), Create("c"), Fsync("c")`: `c` exists after recovery
  but the earlier overwrite of `a` does not, so the recovered state is no operation's.

3.1's statement already allows the second family ("data written without fsync can recover
without the bytes whose writeback had not completed"), and the first, since bytes past a
file's old size read back as 0x00. Per-file entries and the whole-state rule cannot both hold.
Decision (open question 8, option b): M2 keeps per-file entries, and the crash checker applies
3.1's statement to them. A recovered image passes when its names, kinds, link counts and sizes
are those of one state P in the allowed range, and each regular file's byte at each offset is
that file's byte (0x00 past its size) at some state between its last acknowledged fsync's and
P (`crash.rs` `allowed_per_file`). With M1's entries the checker keeps the whole-state rule.
The full crash set then passes, 6,509 images with 0 failures, 274 of them by the per-file rule
alone; the fault sites and ENOSPC cases pass with it.

Two fault checks changed with it. `node-read` faults a checkpoint, and the fsync after it
logs `a` only, so another file's append recovers at its new size with 0x00 bytes: the site now
accepts the per-file rule. `journal-scan` read the entry at the region's start, which is the
base volume's own fsync's (the ring does not restart at a checkpoint), so it refused an
allocation of that older entry's size; it passed before only because another 16 KiB
allocation happened during recovery. It now reads the fsync's entry at the ring's head.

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

Claim: replaying any prefix *o1..oj* onto *M* allocates at most `g(o1) + ... + g(oj) + T`
blocks, where *T* (step 3) counts DATA runs that shrinks restarted while their page stayed
dirty. The grants fit in `free(M)` less the global reserve, and *T* is paid from that
reserve.

1. Replay applies the same operations in the same order to the same starting tree, as one
   transaction. The node contents after each operation depend on the keys, not on whether
   a node was freshly copied or edited in place, so each operation sees the same logical
   tree it saw when admitted, and its splits are the same.
2. Copy-on-write copies a node at most once per transaction. An operation's allocation in
   replay is therefore at most its admitted paths' nodes not yet copied, its splits and its
   space-tree changes: at most `g(oi)`, because replay's set of already-copied nodes is the
   original transaction's for the same prefix.
   <!-- claim-lint:ok: simulator ENOSPC cases rewrite-replay and rewrite-shrink, 2 of 2 passing (iterations 13 and 18); full crash set 6,449 of 6,449 with 17 DATA records skipped (iteration 19) -->
3. DATA records. An entry logs each dirty page changed since the previous entry, so a page
   rewritten across *k* entries has *k* DATA records, and each applied record takes a fresh
   copy-on-write block. Applying all of them would cost *k* blocks against one reserved
   block (the review of the M1 head measured 1,028 replay blocks for 16 rewrites of a
   64-page file). Replay therefore applies only the last DATA record of each page's *run*
   (`journal_apply::supersede`, a first pass over the prefix). A run is the page's records
   with no shrink of its file between them that reaches the page: an INODE size decrease or
   a TRIM ends the runs of the page it cuts and every page after it, and a TRIM_STEP or a
   CREATE of the same ino number ends all of the file's runs. Skipping the earlier records of
   a run is exact: with no shrink between, the later record's bytes cover the earlier one's
   (its length is the file size cut at the page, and the size did not fall below the page's
   earlier end), and it sets mtime and ctime itself. Growth ends no run.

   <!-- claim-lint:ok: simulator ENOSPC cases rewrite-replay (68 blocks), rewrite-shrink and fsync-fill, 3 of 3 passing (iterations 8, 13 and 18) -->
   The data allocation is then at most *P* + *T*. *P* is the number of distinct pages logged
   since *M*, and each was charged one block when it first became dirty after *M*'s freeze
   (`reserve_data_and` charges pages new to the dirty map), so *P* is inside the grants. *T*
   counts runs restarted by a shrink while the page stayed dirty. A truncate keeps at most
   one partly cut page, and pages wholly past the new size leave the dirty map and are
   charged again when rewritten, so INODE and TRIM shrinks add at most one block each.
   TRIM_STEP and inode-number reuse can add up to the file's logged pages. *T* is not in the
   writes' grants. It is paid from the global reserve, which ordinary admission never grants
   (2.8). Whatever the workload, the data allocation is at most one block per DATA record
   applied, and DATA records are at most the region's blocks (2,048 for 8 MiB), so the
   region's size caps it. The simulator's `rewrite-replay` case (16 whole rewrites of a
   checkpointed 64-page file, each fsynced) now replays in 68 blocks: 64 data blocks and one
   4-block node. `rewrite-shrink` checks exactness across growth and partial truncates.
   Contiguous pages can share an extent, which only lowers the count.
4. Frees in the replay transaction enter PENDING and are not reused within it (reuse rule),
   so the bound needs no credit for frees.
5. Orphan reclaim in the replay commit is funded as today (global reserve and D10's
   recovery certificates). The recovery certificate is priced on the checkpoint the replay
   committed, not on *M* (3.2, review Minor 2).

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
- **Replay is deterministic, and three records check their result.** Replay applies each
  record to the state the original saw (the same checkpoint and the same prefix of records),
  so the `Files` operation makes the same decisions: the target exists or not, a directory is
  not moved under itself, the same victim is replaced. CREATE, SNAPSHOT and CREATE_ROOT also
  carry the ino or root id the original received, and replay fails if the replayed operation
  produces another. REMOVE and RENAME carry no expected ino; they rely on the determinism
  above. A record whose apply fails ends recovery with EIO rather than applying the rest out
  of order.
- **Link counts.** An inode's link count is changed by the record that changes its names, so
  no prefix holds a name whose inode has a lower count than its names. An unlinked inode
  that was still open is an orphan in the replayed checkpoint and is reclaimed by recovery.
- **Ordering with data.** 3.6 (overwriting rename) and 3.3 (extent records after data).

## 6. The checkpoint scheduler

A checkpoint is a v1 commit run by the commit worker. fsync does not start one in M1 except
through a fallback (4.3, 10). Triggers:

| Trigger | Condition | State in M1 |
|---|---|---|
| T1 region | Used plus pending region blocks reach half the region and leave less than one entry with a full run area and a full inline payload free (`CHECKPOINT_ROOM_BLOCKS`, 576 blocks; DEV-330(2)), whichever comes later: 1,472 of the default 2,048 blocks | Implemented (`wants_checkpoint`) |
| T2 reservation and height | The open generation's grants reach half of free space; from M2 also the item count that could raise a tree's height by one (4.2) | v1's trigger unchanged |
| T3 memory | The mount's pinned dirty metadata pages plus its record buffer exceed its share of dirtyable memory, or a reclaim callback (8.4) finds the journal's pinned pages are what it needs | Designed; M2 (the record buffer has no byte trigger in M1) |
| T4 age | The worker's deadline pass, which bounds replay length and the window of unsynced work | v1's deadline pass unchanged |
| T5 explicit | sync, unmount, snapshot creation, freeze | Unchanged |

Rules:

- **Count only the open generation (#3588, DEV-299(3c)).** A frozen generation's grants are not
  counted toward the next checkpoint, and an install does not by itself freeze the next
  generation. With both N's and N+1's grants compared with half of free space, N's alone
  usually crossed the line, and up to 7 commits cascaded in one bbench round. Built for
  journalled mounts: `MountState::open_grants_due` compares the open generation's grants
  (`state.grants.blocks`) with half of free space above the reserve, for both the front end's
  request and `finish_metadata`'s; a v1 mount keeps the outstanding total.
- **A frozen generation's grants settle at its preparation (DEV-299(3b)).** Once N's
  preparation succeeds, its superblock fixes how many FREE blocks N's install takes; N's grants
  beyond that are released before N's writes (`settle_prepared`), and waiting callers are woken.
  N+1 takes FREE blocks in its own preparation, after N installs (a freeze waits while `pending`
  is set), so releasing them early cannot let two generations count the same block. A caller
  refused space while N is frozen therefore retries at N's preparation rather than at N's
  install. Host test `journal_frozen_grants_settle_at_preparation`: paused at N's first write,
  the ledger holds exactly the open generation's grants plus what N's install takes (without
  the settlement, 184 blocks were held for 12 consumed).
- **The checkpoint holds no state lock across apply.** The front end's deferred list is applied
  to the preparation copy in `prepare_attempt`, outside the state lock; the worker's state-lock
  holds in small-files are about 1.7 us each (1,479 holds, 2.56 ms in total, iteration 54). The
  44.6 ms quoted earlier as the worker's mount-lock hold was the device publication lock held
  across write-cached and flush, which no foreground call takes.
- **Checkpoints run in the background.** Their preparation (reap, space-tree apply, writes)
  runs in the worker without the mount lock, as v1's preparation does. A finding from the
  A/B (iteration 6): with fsync no longer committing, the orphans that earlier rows left are
  reaped by the next checkpoint, so sequential-write's first checkpoint grew from 6.9 to
  13.7 ms of `commit/prepare-reap`. The work is not new, but it should be run by T4 while
  the mount is idle rather than inside a foreground-waited checkpoint.
- **Near full, T2 dominates.** In the ENOSPC fill, about 950 checkpoints ran for 8,363
  fsyncs. That keeps the replay need small but costs two flushes each; M2's per-type
  constants (4.2) are what reduce it.
- **fsync during a checkpoint.** M1 waited (the `frozen` fallback). M2 writes entries during
  a checkpoint (3.7): records carry record numbers, a checkpoint's superblock names the first
  record number it does not contain and where its entries start, and recovery from any
  checkpoint replays the records from that number on. The ring is reused only behind the
  durable checkpoint's entries.

### 6.1 Publication without the foreground's lock (DEV-303(3))

**What the foreground waits on (iterations 94-97).** Splitting each small-files call by the
checkpoint's phase when it starts (a temporary phase flag set at freeze, install and the
replay's end) shows no per-call cost of a checkpoint running beside the foreground: in the
frozen window namei is 1.29 us against 1.39 with no checkpoint, the write 3.24 against 3.32.
The rise is one call per checkpoint. The first foreground call that wants the mount lock after
N installs waits 3.6-4.4 ms, which adds 0.35-0.40 us to the mean of whichever piece it lands
in (namei in some samples, the write in others). In that window the commit worker replays N+1's
record onto N's installed view under the mount lock, `MATERIALIZE_STEPS` (8) records per
hold, and takes the lock again at once from its freeze loop, so the waiter gets it only when
the replay is done. One sitting (8 samples, 24 installs): 8,082 records per install (130,131
`Open`, 63,124 `Remove`, 707 `Create`; the removes and creates are the front end's list that
the sample's `remove_all` settled while N was frozen), replayed in 34,256 holds, 614 ms of
host time in total, against 11 ms for the 80,000 inode refreshes. Waits for the lock itself, the
iteration 85 figure of about 0.3 us per acquisition, are this stall spread over a sample's
acquisitions. Without it they are a few microseconds per sample.

**Design.** The replay becomes the worker's own work, done without the mount lock, as the
preparation's front-end apply already is (`prepare_attempt` replays `frozen.front` onto its
copy with no lock). Under the mount lock stay only constant-time moves:

1. *Install* (unchanged hold): N's next view becomes `replay_seed`, the replay copy built in
   preparation becomes `next_files`, the materialize flag is set, as today, and the replay is
   marked as the worker's (`replay_away`) unless the mount is D8 funded.
2. *Take* (a short hold): the worker moves the copy out of `next_files` (when N+1 logged its
   first record only after the preparation, there is no copy, and the worker makes one from
   the seed here with `restart_copy`, which copies only the unfrozen state, as a holder's
   share does after a refusal; that was two installs in three in the sittings), and moves the records logged so far out of N+1's log into a
   segment it owns (`ReplayLog::take_records`: the page table moves, no record is copied and
   no memory is allocated; the log stays in place and takes the next record into a new page).
3. *Replay* (no lock): the worker applies the segment's records to the copy, oldest first,
   with a preemption point per record. Meanwhile the foreground works on N+1's scratch view,
   which reads N's pages, and keeps appending records to the log, as it does today while the
   replay is pending.
4. Steps 2 and 3 repeat while the log holds more than `REPLAY_TAIL` records
   (`MATERIALIZE_STEPS`, 8), up to `REPLAY_ROUNDS` (4) segments. Each round's segment is
   what the foreground logged during the previous round's replay, so the rounds shrink when
   the worker replays faster than the foreground logs. They need not: one trace had rounds of
   8,253 and then 7,806 records.
5. *Tail* (short holds): the worker applies the rest from a cursor into the log, at most
   `REPLAY_TAIL` records a hold, the bound the holders' shares had. The records stay in the
   log, so a refusal here restarts from the seed and the log's first record, as in step 3.
6. *Swap* (the hold that applies the last record): the worker puts the copy back as
   `next_files` and runs the existing completion (`materialize`'s Done branch: constant
   moves, the scratch view and N's pages go to `stale_views` and are dropped outside the
   lock). The worker took a reference to N's front-end list at its first hold, so the
   completion drops a count and the worker drops the list (up to 16,000 records) after the
   lock. It wakes waiters.
7. *Refresh* (short holds): the worker clears N's refresh list in shares of
   `MATERIALIZE_STEPS` (about 1.1 us a hold at 0.14 us a step) right after the swap, rather
   than leaving them to foreground acquisitions.

**Rules while the replay is the worker's.** `materialize` does no replay share (a foreground
holder skips it and does not restart a copy), and a caller refused with `ReleaseViewBusy`
waits for the swap's wake instead of looping to help. A front-end settle that finds N's list
installed with the replay and not yet in the open view waits for that wake too, rather than
apply the list to the scratch fork the swap discards (land once, DEV-328(2); NOTES.md); when a
refusal has parked the replay (`memory_wait`), it applies the list to the fork as before. The
freeze loop runs the worker's replay instead of shares. The segments are N+1's record as much as the log is: the replay is whole
only with the segments and the log applied in order.

**Failure and memory.** A refused allocation during an off-lock round drops the copy outside
the lock, records the memory wait and parks the segments in `MountState` (fixed slots, moved
whole); the replay stays the worker's, and its next pass restarts from N's installed view
(`restart_copy` of the seed, as the shares path does after a refusal) and applies the parked
segments again, then the log, so a refused replay still starts from its first record
(DEV-88(3)). Any other replay error fails the mount as `replay-open-generation`, as today. A
mount that fails while the worker is away is seen at the next hold; the worker drops the copy
and its segments outside the lock. A D8 funded mount (`deferred` set) keeps the shares path
unchanged. The unfunded shares path stays as the baseline: the simulator runs it with
`BREENFS_SIM_REPLAY_SHARES=1` and host checks with `measurement::ReplayMode::Shares`, which
also cover the share checks the off-lock path has its own variants of.

**What still takes the lock.** Freeze, install, take, the tail holds, swap and the refresh
shares: each a constant number of moves, at most `REPLAY_TAIL` records or at most
`MATERIALIZE_STEPS` inode refreshes, independent of the record's length, except the front
end's landing in the swap (`Namespace::installed`, a pass over the overlay: 0-174 us at up
to 20,100 entries; Q18). The foreground's operations still serialize among themselves on the
mount lock, so a swap the foreground reads without the lock would save only the swap's own
hold; that is the deviation from the ruling's example, stated in section 11.

**Predictions (written before the build).** In a small-files sitting: (P1) no foreground
call waits more than 100 us for the mount lock after an install (today one per install
waits 3.6-4.4 ms); (P2) each piece's mean falls by the stall it carried, so the write and
namei means each drop by 0.15-0.40 us in the samples the stall hit and the phase split shows
no call above 1 ms in the replay phase; (P3) calls in the frozen window cost what they cost
with no checkpoint, within 0.1 us, as today; (P4) the worker's mount-lock hold time per
sample falls from tens of milliseconds of host time to under 2 ms.

**Result (iterations 97-106).** Three defects surfaced on the way, each fixed: two installs
in three had no replay copy (N+1's first record came after the preparation) and fell back to
holders' shares; a freeze that moved a full front-end list did not wake the creates waiting
on it (`front_await_freeze`), which slept to the preparation's grant settlement, 88-113 ms
later; and the simulator resumed a parked foreground only at the worker's next device call,
so a long CPU-only pass held the parked foreground until it ended. In the final A/B (3 alternating pairs, 24 samples
each, load 15 falling to 11), off-lock against the shares path at the same build
(`BREENFS_SIM_REPLAY_SHARES=1`), pooled sitting medians:

| Piece | Off-lock | Shares | Off-lock by phase: no checkpoint, frozen, replay pending |
|---|---|---|---|
| namei | 1.61 us | 1.77 us | 1.66, 1.66, 1.49 |
| front create | 3.09 us | 2.95 us | 2.98, 3.22, 2.92 |
| write | 3.65 us | 3.55 us | 3.67, 3.76, 3.55 |
| front unlink | 3.49 us | 3.89 us | (frozen only) 3.83 |
| stat | 1.31 us | 1.27 us | (frozen only) 1.32 |
| stat.cached | 0.38 us | 0.36 us | (frozen only) 0.38 |

The replay-pending window now holds about 2,400 calls a sample, costed as calls with no
checkpoint; under shares it held 0.3 calls a sample, the stalled one (3.9 ms for namei).
Unlink and stat run entirely while a checkpoint is frozen in small-files, so the case has no
"without" for them. P1: foreground waits over 100 us per sample, median 0 (max 3) against 1
(max 18); the ones left are the freeze and install holds (100-334 us) and the landing above,
and the largest (2.1-8.8 ms in a sample) fall on the first sample after a sitting's remount.
P2 is not shown at this noise: off-lock is lower for namei in 2 of 3 pairs, for the front
unlink in 2 of 3, for the write in 1 of 3 and for the front create in 1 of 3, while the host
alone moves stat.cached 0.30-0.38 us between sittings; what did move is where the time goes,
the replay-pending window costing what a call with no checkpoint costs. P3: frozen-window calls are within 0.1 us of no-checkpoint calls for namei and
write; the front create's frozen mean includes its full-list waits. P4: worker lock time per
sample 1.45 ms (max 2.94) against 3.25 ms (max 47.2). One shares sitting waited 27.4 ms per
sample on the lock, against 0.77-0.88 ms off-lock: once the foreground runs from the install
wake, it contends with each 8-record share.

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

### 7.1 The front end as built (first cut, simulator only)

Not on main: this section describes the front end in draft #3594, which the journal's PR to
main leaves out (DEV-299(3a)); `front.rs` and the `front_*` functions named below exist only
there.

`kernel/src/fs/breenfs/front.rs` holds the overlay (`Namespace`): name entries (inode number
and directory index, or removed), inodes, per-tree next inode numbers, each tagged with the
open generation that set it. It is off in the kernel (`front::FEATURE`) and on in the
simulator with `BREENFS_SIM_FRONT=1` beside `BREENFS_SIM_JOURNAL=1`.

- **What takes the front path.** A regular file's create in a non-staged directory, a closed
  file's last unlink (one link, no open descriptor or vnode, no pending trim), and the inode
  edits of files the overlay holds (a write's size and times). Each runs the tree path's
  checks, updates the overlay, appends its journal record (`Change::journal`) and defers the
  same `Change` to `OpenFiles::front_deferred`. The mount must have one root, no staging, no
  tagged tree, no D8 overlay and no failure; otherwise the operation takes the tree path.
- **Reads.** `lookup`, `stored_inode`, `inode` and readdir (`front_read_directory`: the
  tree's entries whose names the overlay does not hold, then the overlay's present names in
  index order) consult the overlay first, and so does `parent` (a listing's `..`), since the
  front end's operations leave a directory's kind and parent as they are. Other reads and
  mutations settle the front end first (`front_settled`).
- **Settling does not wait.** While generation N is frozen with a front list, the open view is
  N+1's scratch fork, which lacks N's changes. Settling applies N's list to the fork
  unrecorded (N's next view holds it already, `front_frozen`), then applies N+1's own list,
  recording each change in N+1's replay log, as a tree edit's own record would be.
- **Checkpoint.** `finish_freeze` moves the list to the frozen generation;
  `prepare_attempt` applies it to the preparation copy before anything else, in order. Install
  drops the overlay entries of the installed generation. A dropped inode leaves the inode
  cache too (`forget_front_inodes`): one set while a generation was frozen has the block
  count from before that generation's drain, and only the tree has the right one.
- **Space (DEV-299 round).** A generation's front-end grant is priced on the set of tree nodes
  its changes can copy. Each object a change touches (the directory, the new or removed inode,
  the orphan list) is walked once per generation, from the open view's root down the children
  whose key range can hold that object's items, without reading leaves
  (`btree::object_nodes`, `Files::front_object_nodes`); the nodes not already copied in the
  open generation join the generation's set. The bound is that set, plus a split per 16 new keys
  at each level, priced with the SPACE changes those copies make (`front_budget`); each
  operation is granted the bound's increase (`MountState::front_grant`). A data write to a
  file whose create the open generation's front end holds joins the same bound: its EXTENT keys
  and SPACE changes are added and its data blocks granted (`front_data_grant`), rather than
  pricing its own uncopied path (777 blocks a write while a checkpoint was frozen). Full scale:
  about 1,100 priced nodes for 60,000 creates and 60,000 unlinks, against a bound that had
  reached 1.63 M blocks for one generation.
- **Bound.** At 32,768 deferred changes (`FRONT_MAX`) a create or unlink waits for the next
  freeze and then takes the front path again; the front end asks for a checkpoint at half that.
  (Raised from 16,384 in rig check 14: a request at 8,192 froze small-files' 10,000-file create
  burst part-way, so the checkpoint wrote and then deleted files the burst's unlinks would have
  cancelled in memory.)

Results of the first cut (iteration 50, superseded by the attribution below), full scale,
journal on, small-files per call (10,000 each), journal only against journal plus front end:

| Call | Journal only | With the front end |
|---|---|---|
| open (create) | 11.58 us (operation 9.01: edit 7.07, reservation 1.48) | 6.26 us (operation 3.55: edit 2.21, reservation 0.05) |
| write | 4.63 us | 14.59 us (operation 8.02, of which wait 4.68) |
| unlink | 16.88 us (operation 15.64: edit 10.36, reservation 4.84) | 4.79 us (operation 3.62: edit 1.80, reservation 0.04) |
| stat | 1.22 us | 1.83 us |
| checkpoints in the case | 0 | 3 (44.6 ms of worker mount-lock holds) |

The front end removes the B-tree edit and the reservation walks from create and unlink, as
designed. The create row (`std::fs::write`: open, write, close) does not improve, because the
write after the create got slower: it waits on the mount lock and for installs while the
case's checkpoints run, and it spends 6.3 us per call outside its operation span, against
about 0 without the front end (sys.write 4.63 us, operation 5.03 us). stat got slower for the same
contention, as far as the counters show; its path-cache hit (23-24 locks, 1.18 us) is
unchanged by the overlay, so the 0.62 us target needs namei work as well (10.2).

**Attribution (DEV-299 round, iterations 52-61).** The 6.3 us was two things. Span times had
been read from the host's wall clock while syscall times are on the simulator's virtual clock;
on one clock the write's time was its `wait` (about 15 us): writes refused space while N was
frozen, each parked until N's install. The refusals came from the front-end bound (1.63 M blocks
for one generation) and from each write pricing its own path (777 blocks). Both are fixed
above, and N's grants now settle at its preparation (6). Write-path stage marks
(`write-entry`, `write-admit`, `write-pages`, `write-inode`, `write-copy`, `write-attrs`, in
profile kernels and the simulator) attribute what remains. Per call at bc49da51a, full scale,
journal and front end on, host load 24 to 47 (rows move 10-30% with load, 9.3):

| Call | Time | Parts |
|---|---|---|
| open (create) | 8.19 us | namei 2.75; filesystem create 4.14 (the overlay insert with the new node and open file 1.61, the checks before the grant 1.12, finish_create_open 1.07, edited 0.34, reservation 0.34); syscall, copy-in, credentials and descriptor install 1.30 |
| write | 3.73 us | pages 1.25, reservation 0.63, admit 0.44, copy 0.37, inode 0.36, entry 0.32, wait 0.29, attrs 0.12 (iteration 56) |
| close | 0.31 us | |
| unlink | 6.49 us | filesystem 4.66 (inode-edit 1.77, wait 0.80, reservation 0.70); namei and the rest 1.83 |
| stat | 1.53 us | path-cache hit 0.72; syscall, copy-in and credentials 0.28 modeled; the rest 0.53 |

Rows: create 12.07 us (target 4.9), unlink 6.51 (3.2), stat 1.530 (0.62), fsync 0.104 ms (M1's
0.37 ms). No single part closes the gap: each of create's parts outside B-tree work is a
microsecond or so (10.2's floor assumed 0.3 us for the overlay update and record append; the
front create's operation is 4.1 us), and namei, the descriptor and the write are each larger
than the row's whole budget allows. The targets are not met, so rig check 2 was not taken.

The judgement run (`full`, 5 repetitions and 21 aging rounds, journal and front end on, at
a4981b594, quiet host, load 7.61 at start): create 10.57 us (target 4.9), unlink 5.85 (3.2),
stat 1.333 (0.62), fsync 0.104 ms (M1's 0.37 ms); flat across the aging rounds (create
9.78-10.66, unlink 5.23-6.21); crash full set 10,216 of 10,216, ENOSPC and fault sites 0
failures. The walk row is 53.6 ms per 10,000 files against the rig's 2.09: during the timed
walk the simulator writes 162,133 tree nodes and runs a checkpoint, as a readdir that meets
a frozen generation's front-end list applies that list to the open fork in the foreground
(design 7.1, "Settling does not wait"). That is open question 17.

**The walk (iterations 66-67).** Counting settles by caller during the timed walk found one per
sample, and it came from `parent()`. It had no frozen list to apply: the walk's own 2,000
setup creates were still the open generation's list. The VFS asks the filesystem for a
directory's parent to fill a listing's `..`, and `parent()` ran a settling pass, so the walk's
first opendir applied the whole list in the foreground. `parent()` now reads through the
overlay. The `front-readdir` ENOSPC case asks the root's parent while the overlay holds
names, and fails on the old code. At 90167a887 (`full`, journal and front end, load 6.92
rising to 12.89 during the run), the walk is 1.878 ms per 10,000 files against the rig's
2.0875 (-10.0%; aging rounds 1.686-2.132), with 0 node writes in the timed walk. Create
12.06 us, unlink 6.68 and stat 1.681 are above the quiet run's 10.57, 5.85 and 1.333 because
the load rose. Crash full 10,216/0, ENOSPC and faults 0 failures.

### 7.2 Cancellation (DEV-302(5), simulator only)

Also only in draft #3594. An unlink of a file whose create the open generation's deferred list
still holds cancels that create, rather than deferring a removal for the checkpoint to apply
after the create.

- **Which creates.** The overlay keeps a birth per file the front end creates
  (`front::Birth`): the create's index in the deferred list, its journal record number and
  the indices of up to six later inode edits of the file (`BIRTH_EDITS`). A freeze, which
  moves the list, and a settle, which applies it, bump the overlay's stamp and so end the
  births made before them. An unlink cancels when the birth is current, the file has at most
  six edits and the journal is not refused (`front_cancellable`).
- **An fsynced create is cancelled too (DEV-330(2)).** An fsync that writes an entry takes the
  whole record buffer (`JournalRecords::taken`), so a service's log fsync in the middle of a
  create burst takes the burst's creates. Until DEV-330(2) such a create was not cancelled,
  and the checkpoint applied both it and its unlink: in the attribution of 9 December, 7 of
  14 small-files samples on main had another process's entry in the window, and their
  unlinks cancelled 4,419 of 10,000 creates (median). Cancelling it is safe because the
  journal keeps the create, its edits and the unlink's Remove in order: a recovery that
  replays the entries written so far reaches the state of that prefix (the file present if
  the Remove is in no entry yet, absent once it is), and the checkpoint that applies
  `Vanished` contains each of those records, so no replay after its install runs them. The
  ENOSPC case `front-cancel` expects the fsynced create and the create another file's fsync
  logged to cancel, and the crash corpus's workloads of both kinds check the recovered states.
- **What changes.** The create becomes `Change::Vanished { dir, ino, at }` and the file's
  edits become `Change::Cancelled`. At the checkpoint, `Vanished` advances the tree's next
  inode number and the directory's next index and sets the directory's times
  (`Files::front_vanished`, which refuses with EIO unless the tree's next inode number is the
  file's), so the numbers the tree hands out next, and readdir cookies, are those a replay of
  the journal would give; `Cancelled` applies no change. The overlay marks the name removed,
  keeps the inode with no links, and records the directory's new size and times; the unlink
  takes the orphan pin and forgets the cache, as the front unlink does.
- **Appended records.** The create's and edits' journal records stay where they are (record
  numbers are positions other births hold) and the unlink appends its `Remove` record, so a
  recovery that replays the journal before the checkpoint runs create, edits and removal and
  reaches the state the cancelled apply leaves. The checkpoint writes no record of its own for
  the cancelled file.
- **Blocks.** The file's create is not applied to the tree, so it holds no tree blocks. Its create
  grant and any data grant stay in the open generation's ledger and settle at that
  generation's preparation, as the front end's other grants do (7.1, "Space"); its dirty pages go
  with the unlinked file's cache. The bound counts live changes only (`front_live`: the list
  less its `Cancelled` entries), capped at twice FRONT_MAX entries.
- **Checks.** The crash corpus gains ten create-and-unlink workloads (with and without data,
  a 70,000-byte file, a re-created name, two creates, an fsynced create, a create another
  file's fsync logged, a checkpoint between), appended after the others so their seeds stay;
  they are recorded from a second run with no snapshot between operations, since a
  snapshot's file reads settle the front end. Crash small: 294 of 294 with 8 cancellations.
  Two mutants fail it: without the unlink's `Remove` record, 8 images; without the
  directory's next index, `front-cancel`'s cookie check.
- **Effect.** At reduced scale 6,300 of 12,012 unlinks cancel and the changes the
  checkpoints apply drop from 30,117 to 23,880. In the sittings before #3610 (iterations
  84-89, on the v1 image the mount converted), the base had full-list stalls, samples where
  an unlink waited for a whole commit (unlink.fs 17-18 us), and the head had none (2.4-4.0
  us in each sample). On the journalled image of the final sittings neither side stalls, and
  the front unlink is 4.40-4.59 us against the base's 4.11-4.40 (design 12 Q16). At full
  scale most unlinks come after a freeze has ended their births (6,025 of 60,006 cancel in
  one run), since a sample's 10,000 creates fill the request threshold first; raising
  FRONT_MAX fourfold so a sample fits in one generation made namei and the write slower
  (iteration 86).

### 7.3 Folded inode edits (DEV-309(4), rig check 7)

An inode edit of a file whose birth is current and holds no edits yet does not join the deferred
list. It rewrites the file's create in place as `Change::Born { dir, name, at, ino, after }`
(`front_born_alone`, `front_put_inode`), and the next such edit replaces `after` again. A
file's create, write and close are then one deferred change instead of two.

- **Why.** In rig check 7's attribution sitting, 20 of 40 samples had two waits for a full list:
  after N installs, N+1's replay holds off the freeze, and 10,000 files at two changes each pass
  FRONT_MAX (16,384) at file 8,192. That wait holds 101% of the middle group's excess per create
  (`rig-check-7.md`).
- **Apply.** `Files::create_born` runs the create with the edited inode's mode, uid and gid,
  checks that it hands out the same inode number, and stores the edited inode with the tree's
  own block count and generation. It stores what the create and then each edit would store, since
  each edit sets the fields it changed from the inode before it (`ops::create_born`'s comment).
- **Journal.** Each folded edit still appends its own `Inode` record, so a recovery that replays
  the journal runs the create and each edit, as before. `Born` writes no record of its own.
- **Cancellation.** An unlink cancels a `Born` as it cancels a `Create` (7.2). A file each of whose
  edits was folded has no edit indices, so its births no longer reach the six-edit limit
  through writes; a first edit that is a time-stamp touch (`Change::Touch`) is not folded, and
  the inode edits after it join the list and count as before.
- **Checks.** Host test `a_written_files_inode_edit_is_folded_into_its_deferred_create`; the
  ENOSPC case `front-cancel` now expects a create with eight appends to cancel.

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

Rig check 1 (`rig-check-1.md`) measured the journal's fsync at 0.160 ms (Breenix median over
24 samples), near the multiplicative figure. The additive assumption was wrong: most of the
missing guest work went away with the commit. The -24.7% above also compared the simulator
with the rig's fresh value; against the rig's pooled median of the same boot (0.787 ms) the
simulator's aged main fsync (0.749 ms) is within 5%.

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

Done in the M2 round, from profile bfs2-rc1-prof-221f5a8-20261206 (rig check 1's sitting),
with each stage's profile instrument overhead removed (a tally 5 ns, a stage mark 9 ns):

| Constant | Value | Source |
|---|---|---|
| `CREDS_SNAPSHOT_NS` | 94 ns | `stat.creds`, 113 ns less two tallies and a mark |
| `PATH_COPY_IN_NS` | 63 ns | `stat.copy-in`, 77 ns less a tally and a mark; replaces the host's unchecked copy |
| `READ_TO_USER_PAGE_NS` | 96 ns per 4 KiB page | read's uaccess stores by PC sample in the sequential case (101 samples at 4,000 Hz over 262,144 pages) |

Not added, with the reason:

- **Per-lock cost.** stat's resolve takes 23-24 spin acquisitions per call in the simulator
  against 22.98 in the profile, so the work matches, but the guest's per-lock time could not
  be isolated: lock samples are partly inlined into their callers (openat's locks cost under
  9.6 ns, stat's 23 ns). A single-meaning constant could not be measured, so no per-lock constant was fitted.
- **write's copy from user.** Its samples are moved to the IRQ unmask (`kva::release` holds 41%
  of write's samples), so it stays native.
- **The warmed grant backlog.** Not a constant: it is the worker's checkpoints overlapping
  the foreground. With the worker on its own host thread (iteration 33), the `warmed` sitting
  gives 3 small-files commits per sample, the profiled journal sample's 3, and 8 sequential
  publications against its 8 once the host dirty limit follows the charge as the kernel's
  does (iteration 35). The earlier inline worker gave 0-1 (iteration 25).

The simulator's native segments are timed with the thread's CPU clock (iteration 23), and the
gate runs on a quiet host. The gate's result at 1481dbd9e is in `calibration.json` (iteration
37): create +7.8%, stat -10.3%, unlink -14.7%, fsync -12.3%, sequential-write +22.8% and
sequential-read -5.9% against rig check 1's before half, 6 of 6 within 25%. The mmap FS part
(-64.1%) cannot be calibrated: rig check 1 did not profile the file-map case, the rig's
figure includes mapping setup outside the filesystem, and lane H's 1.53 us came from stage
marks at 659ce07 that a 4,000 Hz PC sample cannot split for one 3 us call per sample. Three
counters miss: fresh sequential-write publications and flushes (8 and 16 against 12 and 24,
measured on main at 42b5f29d0, older than rig check 1's trees, which the simulator matched
only through the earlier two-writer assumption; the warmed counter from rig check 1's
journal-build profile matches at 8), and path-cache invalidations (70,000, 7 per file, against
the profile's 70,735; this round did not identify the operations behind the other 735).
Verdict: fail.

### 9.4 Per-row trust and the gate at 5b6aaab (DEV-298(3d, e, g))

A row that passes its band may be quoted even while the gate's overall verdict fails; the
verdict in calibration.json is not edited.

Rig sitting 2 (iteration 41) re-referenced the two fresh sequential counters on main 35bb0df7d,
the base of this branch: the sequential case started 12 publications, 11 had completed at the
after snapshot with the 12th in flight, and 22 flushes had completed, 2 per publication. The
references 12 and 24 therefore stand, and the simulator's 8 and 16 are a real miss, not a
stale reference. The sitting's file-map profile does not settle the mmap row (open question
10): its window holds 14 mmap calls (the timed file map among them, the rest from exec and
the loader), whose entry-to-exit mean is 0.693 us and largest 3 us, against the row's
3.458 us. It bounds the timed call's whole syscall at 3 us but cannot split the filesystem part
from the VMA work, so the gate keeps its FS-part reference and the row stays unquoted.

The gate at 5b6aaab (5a), quiet host (load 7.37 -> 7.92), against rig check 1's before half:

| Row or counter | Simulator | Rig | Error | Band |
|---|---:|---:|---:|---|
| disk.create | 15.38 us | 14.81 us | +3.8% | pass, quotable |
| disk.stat | 1.122 us | 1.322 us | -15.1% | pass, quotable |
| disk.unlink | 16.517 us | 19.24 us | -14.2% | pass, quotable |
| disk.fsync | 0.583 ms | 0.658 ms | -11.4% | pass, quotable |
| disk.sequential-write | 0.706 s/GiB | 0.5814 s/GiB | +21.4% | pass, quotable |
| disk.sequential-read | 68.12 ms/GiB | 77.26 ms/GiB | -11.8% | pass, quotable |
| memory.driver-mmap (FS part) | 0.561 us | 1.55 us | -63.8% | fail |
| fsync KiB per 4 KiB append | 76 | 79 | | pass |
| fsync flushes per call | 2 | 2 | | pass |
| sequential-write publications | 8 | 12 | | fail |
| sequential-write flushes | 16 | 24 | | fail |
| warmed small-files commits per sample | 3 | 3 | | pass |
| warmed sequential-write publications | 8 | 8 | | pass |
| warmed small-files invalidations | 70,000 | 70,735 | | fail |

Crash full 29,142/0 (journal off, the gate's configuration), ENOSPC and faults pass. Verdict:
fail (the mmap row and three counters); six rows are quotable under 3g.

### 9.5 The gate after DEV-299 (3d, 3e, 3f)

- **The mmap row is reported, not gated (3d),** until M3 changes mapping: calibration skips
  `memory.driver-mmap` rows (`"gated": false`), and the rig's headline still carries the row.
- **The invalidation counter's window.** The rig's small-files capture (fs-before and fs-after
  around bbench) spans the whole case: the sample directory's 100 shard directories and the case
  directory are made before the timed loops and removed after them. The simulator now counts
  that window too (`invalidations_whole`): 70,606 against 70,000 for the timed loops, 3 per
  mkdir and 3 per removal (101 each). Of the rig's 70,735, 606 are therefore the case's own
  setup and removal. In the sitting 2 captures (main, 8 samples), the remainder is 129 in the
  quiet samples (735, 735, 735 and 741) and more where more background activity ran (749, 758,
  871 with 11-35 commits); each sample also made 3 creates, 6 writes, 2 renames, 3 setattrs and
  10 fsyncs outside the case directory. Profile kernels and the simulator now count
  invalidations by site (`path_invalidations name attrs replace touch`); the simulator's whole
  case is name 10,101, attrs 30,303, replace 30,202, touch 0. Sitting 3 (main 8cfc841dd with
  those counters, 8 samples) gave name 10,105, attrs 30,319, replace 30,209 and touch 100 in the
  quietest samples (70,733): the 127 beyond the case's 606 are 100 touches in each sample,
  which the simulator does not make, and 27 from the operations outside the case directory.
  The counter stays a fail at its exact reference.
- **The walk row (3e).** The gate compares disk.walk with the headline of record's Breenix
  median, 2.0875 ms per 10,000 files (hl-main-8cfc841dd-20261207-a). Sitting 3's walk profile
  puts the row in the kernel's directory reads and opens (getdents64 7.4 us per call; user
  time under 1% of the window), which the simulator runs. The same sitting profiled
  659ce0706 (hl-buddy's commit): its walk is not faster (2.330 ms median against 2.147,
  intervals overlapping), so the headline's rise from 1.546 to 1.804 is not a change on the
  walk's path; it splits into Breenix +7.0% and Linux -4.4% between the two sittings.

## 10. M1 results

### 10.1 Against the M1 targets

Simulator, journal feature on, branch head (iterations 5-9, and 13-19 for the review fixes):

| Target | Result |
|---|---|
| fsync <= 0.37 ms (kill > 0.55 ms) | 0.103 ms simulated; 0.137-0.320 ms corrected (9.1); 0.103 ms in each of 21 aging rounds |
| 1 flush per fsync | 1 (32 flushes for 32 fsyncs); 0 commits in the fsync row |
| <= 12 KiB written per 4 KiB fsync | 8 KiB in 1 write call (a 2-block entry: 72-byte header, records, 4 KiB of data) |
| Bounded crash suite passes, with the journal's crash points | 6,449 images, 0 failures; 4,102 replays; negative control fails 12/135 |
| ENOSPC respects the replay reserve | 7 of 7 cases pass, including `fsync-fill` (4.3; replay used 65 of 4,666 free blocks) and `rewrite-replay` (68 blocks against a 64-block grant) |
| Fault sites | 8 of 8, including `journal-append` (the entry write fails: fsync returns EIO and the mount latches) and `journal-scan` (recovery's entry buffer refused: ENOMEM, then a later mount recovers the fsync) |

Journal off, the same tree measures as main (fsync 0.554 ms at the M1 head, 0.560 ms after
the review fixes, iteration 19), so the feature switch is the only behavioural change.

### 10.2 What limits the M2 targets

Per-syscall virtual time at 1481dbd9e, journal and per-file entries on, full scale, quiet
host (iteration 38; iteration 27 had the same parts at 8eb31faf3). The three rows pass the gate
at that head (create +7.8%, unlink -14.7%, stat -10.3%), so these are calibrated; the front end
(7) is not built, so the last row is a floor from the measured parts, not an M2 measurement.
Totals are per call over the 10,000-file case; the row medians are create 15.61, unlink 16.18
and stat 1.069 us.

| | create (open + write + close) | unlink | stat |
|---|---|---|---|
| Target | 4.9 us | 3.2 us | 0.62 us |
| Simulated | 16.10 us (11.30 + 4.49 + 0.31) | 16.69 us | 1.18 us |
| B-tree plan and edit in the foreground (removed by 7) | 9.19 us (create 6.92, write 2.27) | 10.41 us | 0 |
| Reservation walks (replaced by 4.2's constants) | 3.06 us (1.46, 1.60) | 4.93 us | 0 |
| The rest: syscalls, path copy and credentials, resolve, descriptor, waits | 3.85 us | 1.35 us | 1.18 us |
| Floor with the front end (the rest plus a directory-index update and a record append, about 0.3 us) | about 4.2 us | about 1.7 us | 1.18 us |

- **create** is limited by the path walk and the descriptor work around the operation (2.48 us at 1481dbd9e
  of open outside the create operation; 0.39 of it was the descriptor install at 8eb31faf3), then write's 0.62 us
  outside its edit and reservation. The floor is under the target in the simulator.
- **unlink**'s simulated floor is under the target, but lane J measured the rig's unlink path
  walk alone at 3.47 us, above the target, while the simulator's whole non-operation part is
  1.4 us. The simulator runs unlink 15% fast overall, so its walk is likely the part it runs
  much faster than the guest. The target therefore still needs J's path-walk work on the rig.
- **stat** is the path-cache hit itself (23-24 spin acquisitions per call). The front end does
  not shorten a hit; it removes misses (an authoritative namespace that installs do not
  invalidate). The 0.62 us target needs J's hit-path work (fewer locks per component).

fsync after 5d and 5b: 0.103 ms simulated, 1 flush and 8 KiB per 4 KiB fsync, flat over 4 aging
rounds, inside M1's 0.37 ms target. The journal path is not covered by the gate's fsync row
(which runs main's path); against rig check 1's journal half the simulator is 3.5% over round 2
and 36% under the pooled median (iteration 22).

### 10.3 Review fixes (DEV-297(3))

Each fix has a check that failed at b573ec876 and passes at the fix. The simulator cases
run with `scripts/breenfs-sim.sh enospc CASE` or `fault SITE` (the draft set
`BREENFS_SIM_JOURNAL=1`; the journal is now on by default). The
host tests run in vfs-host-tests (recovery_step.rs).

| Review item | Fix | Check, and its result before the fix |
|---|---|---|
| Minor 1, replay reserve | Replay applies only the last DATA record of each page's run (4.1 step 3) | `rewrite-replay`: 1,028 replay blocks against a 64-block grant, now 68. `rewrite-shrink` checks that skipping is exact across growth and partial truncates |
| Minor 2, stale certificate | The certificate is priced on the checkpoint the replay or conversion committed (3.2 step 6) | `single_root_recovery_certifies_after_the_journal_replay`: the mount failed with `stage=recovery-commit expected=certified-cleanup` |
| Minor 3, scan ENOMEM | `journal::scan` returns `nomem()` for a refused entry buffer (3.2 step 5) | `journal-scan`: the refused recovery returned Ok and dropped the entry |
| Minor 4, no contiguous region | `add_region` returns no superblock, and the volume mounts as v1 (2.1) | `no-region`: the mount failed with EIO |
| Minor 5, tables | 2.2, 2.3 and 5 restated from the encoding. Header bytes 60..64 must read 0, and replay checks the record count | Document change. The full crash set runs the count check on 4,892 replayed entries (iteration 19) |
| Minor 6, witnesses | `Flushed` and `commit::Installed` have private fields; `append` writes, flushes and only then creates the witness; the empty fsync gets `flushed()`; `tainted` removed (3.5) | Enforced by the compiler; no runtime test |
| Minor 7, read-only | A read-only mount with no live writer replays into a `MemoryOverlay` (3.1) | `read-only-replay`: the read-only mount missed the fsynced file. It now shows it, the device records 0 writes and 0 flushes, and a writable mount afterwards recovers the same state |
| Found here | The kernel's REF decoder and the scrubber refused REF kind 4 (2.1) | `scrub_passes_the_journal_region`: the journal fixture did not load, and then the scrubber flagged the region as a bad node |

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
- fsync's journal write ran under the mount lock in M1; M2's group commit (3.8) moves it out.
- Read-only mounts replay the journal into memory only when no writable mount of the volume
  is live; beside a live writer a read-only mount reads a checkpoint the writer publishes for it (3.1,
  DEV-356(4)(ii), replacing DEV-298(3f)'s refusal), and v1 volumes keep readers beside a writer unchanged.
- Writability is still decided on *M* before any write, and the certificate is then priced
  again on M+1 when a replay or conversion committed. A below-R0 cut with a journal is
  evaluated twice, which keeps DEV-225(4a)'s refuse-before-writing rule.
- M1 falls back to a checkpoint for mapped dirty pages, during a checkpoint in flight, for
  pending deferred timestamps, for staging and default-tree mounts, and beyond 256 KiB of
  data; the simulator counts fallbacks per reason (`journal::fallback`), and the bbench rows
  and the ENOSPC fill take 0 fallbacks.
- The checkpoint rewrites the logged data into extents, so data is written twice (once in
  the entry, once at checkpoint); for small fsyncs the entry is the latency path and the
  checkpoint's write is amortized across many operations.
- M2 covers 5d (3.8), 5b (3.7), 5c (3.9, on with the journal) and 5a (3.3, 3.4). 5a's
  out-of-line data goes to a run area inside the journal ring rather than to the file's own
  extents, so the checkpoint still places the data and recovery reads only extents a
  checkpoint published.
- The crash checker says plainly that its whole-state rule was stronger than 3.1's written
  contract, and applies 3.1's statement to per-file entries (3.9, open question 8 option
  b); M1's entries keep the whole-state rule.
- 5a's crash mode (DEV-298(3b)) adds two families to each flush epoch's subsets: 16 seeded
  random subsets when the epoch has more than 8 writes (an xorshift stream seeded by the
  workload and boundary), and, for each write of two or more blocks, images that persist
  the epoch's writes except one of its blocks (up to 8 blocks per write, seeded). The
  base volume's ring is filled with stale bytes, so a missing block reads as an older lap's
  content rather than as zeros.
- The simulator's worker runs on its own host thread (iteration 33) rather than as one pass
  between foreground calls, which changed each row's worker timeline; the gate was rerun at
  1481dbd9e.
- The rig check's journal switch is a build-time one (`BREENIX_BREENFS_JOURNAL=1` sets
  `cfg(breenfs_journal)` in kernel/build.rs, and boot mounts then set `FEATURE`) rather than
  a mount option, because the bench volume is the boot root, which no mount option reaches.
  On main the switch is gone and the feature is on by default (DEV-299(3a)).
- Supersession resets at a per-page barrier (a shrink, TRIM or CREATE of the same file covering
  the page) instead of at any later record of the file, so a rewrite that also grows the file
  still costs one replay block per page.
- The front end's checkpoint applies the deferred changes in operation order through the
  existing `Change::replay`, not sorted and batched per leaf as section 7 describes; the
  sorted apply is left until the in-order version's results are understood (7.1).
- The front end covers regular-file create, a closed file's last unlink and those files'
  inode edits; mkdir, rmdir, rename, link, setattr and xattr settle the front end and take the
  tree path, and the path cache is still invalidated on mutation (7.1).
- Front-end space is priced per generation on the set of tree nodes its objects' key ranges
  reach (one walk per object per generation, 7.1), not from 4.2's constants alone, since the
  constants priced each create as if it copied its own path (about 600 blocks), which the
  ledger refused; the per-generation FS node count is gone (Q15).
- The 735 invalidations were attributed mostly off the rig (DEV-299(3f)): the simulator's
  whole-case window and sitting 2's captures account for 606 (9.5); the sitting only splits the
  remainder by site.
- DEV-303(3): the checkpoint's replay moved off the mount lock, but freeze, install, take,
  swap and the refresh shares still take it as short constant-time holds (6.1), because the
  foreground's own operations serialize on that lock and a lock-free swap would save only one
  hold per install.

## 12. Open questions for design review

Questions 1 to 6 were decided in DEV-297(5): (1) M2 implements the CRC-checked tail,
with each record's CRC covering its data blocks' checksums, and crash mode reorders writes
within a flush epoch; with 0 failures there, fsync keeps one flush. (2) and (5) the 256 KiB inline limit
and the 8 MiB region stay, revisited at M4 with rig numbers. (3) Sequence-addressed records
land in M2. (4) Read-only mounts replay into memory (3.1, this round). (6) The tree-height
constants are confirmed against btree.rs before D10 retires.

7. **Read-only mounts beside a live writer.** Decided by DEV-298(3f): one mount per
   journalled volume; a read-only mount beside a live writer is refused (3.1). Superseded by
   DEV-356(4)(ii): such a reader reads a checkpoint the writer publishes for it, and the
   writer's fsyncs take checkpoints while it lives (3.1).
8. **Per-file entries against the whole-state crash rule (3.9).** Decided this round as (b),
   recorded for review. Options: (a) keep M1's
   rule (each entry logs each dirty file; K concurrent writers cost about K x 4 KiB per
   fsync, 0.119 ms at K = 8 against 0.103); (b) adopt 3.1's statement as the checker's rule
   (namespace operations a prefix, each file's bytes at least its last fsync's, any file's
   bytes no newer than the crash), which per-file entries meet; (c) per-file entries that
   also hold back other files' size records until their bytes are logged, which removes the
   first family but not the second. The recommendation is (b), since 3.1 is the contract
   already written and the second family is the ordinary cost of per-file durability.
9. **A simulator that overlaps the checkpoint with fsync.** Done: the worker passes run on
   a second host thread that hands over at each device wait and contended lock (design 9.3,
   iterations 33-34); the gate was rerun with it.
10. **The mmap row.** Decided by DEV-299(3d): the gate drops the mmap row until M3 (9.5).
11. **5a's crash mode.** Decided by DEV-298(3b): seeded random subsets per epoch and
   single-block drops of each multi-block write (11, 3.4). The result is 0 failures, so 5a
   keeps one flush per fsync.
12. **The gate's counter references.** Decided by DEV-298(3d): sitting 2 re-measured the
   fresh sequential counters on main 35bb0df7d, and 12 publications and 24 flushes stand (9.4),
   so the simulator's 8 and 16 are a model gap. The invalidation counter's 735 (DEV-299(3f)):
   606 are the case's setup and removal, which the rig's window holds (9.5).
13. **The front end's create row.** Decided by DEV-299(3b): no state lock across apply, no
   parking until install, stage marks on the write path. Done (6, 7.1); the write is 3.7 us
   with a 0.29 us wait, and create's row is 12.1 us, limited by parts each about a microsecond.
14. **The walk row.** Decided by DEV-299(3e): profile main's walk rise in the next sitting and
   add the walk row to the gate from that profile (9.5).
15. **Front-end grants.** Decided by DEV-299(3c): the trigger counts only the open
   generation's grants (6). The FS node count went too: grants are priced on the nodes the
   changed objects can copy (7.1).
16. **The M2 targets.** Decided by DEV-301(2): targets per piece, each owned and written down
   before its work. This lane owns BreenFS's own share of create and unlink; namei,
   descriptor and syscall, the path-cache hit and stat belong to the VFS fast-path lane
   (fs/vfs-fastpath-20261207), whose paths this lane does not change. Written before the
   work (Dec 7, ET afternoon), measured as the simulator's per-call parts in small-files at
   full scale, journal and front end on, against iteration 58's values at bc49da51a:

   | Piece | Simulator part | Today | Target |
   |---|---|---|---|
   | front create | `sys.open.create` | 4.14 us | 1.5 us |
   | front unlink | `sys.unlink.fs` | 4.66 us | 2.33 us (half) |

   Rig check 2 is taken when the pieces sum to a create at or below 6 us: this lane's front
   create, write and close plus the VFS lane's namei and descriptor parts at their values of
   the day. At iteration 58's values the VFS parts are 2.75 + 1.30 = 4.05 us, so the
   filesystem's open, write and close together would have to come to 1.95 us; the write
   (3.73 us, BreenFS's own path) is therefore part of this lane's work as well, without a
   separate target from the ruling.

   Result of the DEV-301 round at 62183c84b (iterations 68-77). Single full-scale runs move
   25% with the host's placement of the process, so the pieces were read from small-files
   sittings (one warmed mount, 24 samples each) as medians and as ratios to namei, which this
   lane does not change. Nine head sittings: front create 2.33-3.35 us (ratio 1.02-1.16,
   against 1.56 and 1.57 at 8a3ba5cc4); front unlink 3.14-4.44 us (ratio 1.11-1.65, against
   1.71 and 1.95). Neither target is met. In the same sittings the create's sum (namei 2.2-3.0,
   descriptor and syscall 1.07-1.31, front create, write 2.6-4.6, close 0.27-0.33 us) is
   8.5-12.6 us, so rig check 2 was not taken. What the create still spends, each part 0.2-0.6
   us: the mount lock, the path-cache publish (VFS), `edited`'s path-cache updates, the name
   check, the grant, the overlay inserts and one share of close notifications. Taking out the
   largest (the overlay inserts, about 0.6 us) leaves the create at 1.7-2.7 us, and the last
   three code candidates (iterations 71, 72 and 74) measured no change. The unlink piece has a
   second mode: when a sample's changes pass FRONT_MAX while a commit is in flight, unlinks
   wait for that commit's publication (16-18 us an unlink in those samples). Those waits are publication waits (`front_await_freeze`), not mount-lock
   contention: the foreground's mount-lock waits in the same samples are 1.6 ms. The 1.5 us
   create looks out of reach without moving the remaining parts out of the call (the open
   question below). Cancelling a create and its unlink in the same open generation would
   shorten the deferred list, and with it the commits this case waits on.

   The question as first asked: with the B-tree work and the waits gone, create's row is a sum of parts of
   about a microsecond each (namei 2.75, the front create 4.14, the descriptor and syscall 1.30,
   the write 3.73 us), and stat's 0.62 us target is below the path-cache hit plus the modeled
   syscall entry, copy-in and credentials (0.72 + 0.28 us). Should M2's targets be re-set per
   part (the filesystem's own operation against Linux's), with namei, descriptor and
   path-cache work owned by the VFS lanes, or should the front end take on those parts?

   Result of the DEV-302 round at a42855f3c (iterations 79-92). Kept: cancellation (7.2),
   the grant's 64-number inode runs (C1), the create's directory-only refresh (C2) and, in the
   simulator only, a write's part size read without the state lock (W1, a lock per write the
   kernel does not take). The create's notification share (C3) was reverted: it moved the
   drain into the next holder, which in `full` was the timed walk (1.8 -> 3.0 ms per 10,000).
   Final sittings on the journalled image (2 alternating pairs, 24 samples each, load 5.5
   rising to 11.8), base 493f503ea against head: front create 3.20 and 3.55 against 3.34 and
   3.47 us (ratio to namei 1.95, 2.23 against 2.08, 2.11); front unlink 4.11 and 4.40 against
   4.40 and 4.59 us (2.51, 2.77 against 2.74, 2.80); write 4.14 and 4.06 against 3.71 and 3.85
   us (2.53, 2.55 against 2.31, 2.34). Neither target is met, and only the write moved. The
   create's sum in the head sittings is 10.3-10.6 us (namei 1.61-1.64, descriptor and syscall
   1.28-1.30, front create, write, close 0.31), so rig check 2 was not taken. Earlier the same
   evening, at lower load, the sum read 6.7-7.1 us (iteration 89's sittings). In those
   sittings and in iteration 85's, the pieces move together with whether a checkpoint runs
   beside the foreground: a mount-lock acquisition then costs about 0.3 us (diag 6), and
   namei, write and stat.cached rise with it. The 1.5 us create is below the sum of its
   remaining parts in this simulator: lock 0.3-0.5, name check 0.25, the overlay and new
   node 0.74, publish 0.41, the share 0.3, the rest 0.1-0.2 each (diag 4).

   Result of the DEV-303 round (iterations 94-106). DEV-303(3) answered the 0.3 us per
   acquisition: it was one stall per install (3.6-4.4 ms, the replay of N+1's record in
   8-record shares under the lock) spread over a sample's acquisitions, not a per-call cost of
   a checkpoint beside the foreground. The replay now runs on the worker without the lock
   (6.1); calls while it is pending cost what calls with no checkpoint cost. Pooled over the
   final A/B's off-lock sittings: open 6.48 us (namei 1.61, front create 3.09, descriptor and
   syscall 1.78), write 3.65, close 0.31, so the create's sum is 10.4 us and rig check 2 was
   not taken. Neither piece target is met (front create 3.09 against 1.5 us, front unlink
   3.49 against 2.33 us).
17. **The walk with the front end.** Decided in the lane (iterations 66-67): neither option.
   The settle came from `parent()` (a listing's `..`) and applied the open generation's list,
   not a frozen one. `parent()` now reads through the overlay, and the walk is 1.878 ms per
   10,000 files with 0 node writes (7.1). The question as first asked: the walk row is 53.6 ms per 10,000 files with the front end
   against 1.49 with the journal and front end off (iteration 59) and the rig's 2.09: a readdir during a frozen generation with a
   front-end list settles by applying that list to the open fork in the foreground (162,133
   node writes in the timed walk). Should readdir read through the frozen list as it reads
   the open overlay (no settle), or should a frozen list be applied by the worker before the
   next foreground settle needs it?
18. **The front end's landing under the lock.** The install of a generation with no replay,
   and the completion of one with a replay, prune the overlay of the entries the installed
   generation holds (`Namespace::installed`: a `retain` over its names and inodes), 0-174 us
   at up to 20,100 entries, under the mount lock (6.1). The entries it removes describe
   changes the installed tree now holds, so the worker could prune them in bounded shares after the swap, the
   overlay holding them (memory, and a larger map for each lookup) until it does. Should the
   landing become a worker prune in shares, or is a pass of this size under the lock
   acceptable until M2's namespace cache replaces the overlay (7)?
