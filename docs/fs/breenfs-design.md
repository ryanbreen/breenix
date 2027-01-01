# breenfs: Breenix's copy-on-write filesystem (D1)

Design, 2026-10-20, from main at 718994f6. Sections 2 and 3 are the draft of the normative format document,
`docs/fs/breenfs-format.md`. The `filesystem` effort in `docs/efforts/path.json` carries out section 7, and its suite
manifest is `docs/suites/filesystem.json`. The program this belongs to is [the server plan](../metal/server-plan.md).

**Operator decisions and rulings** (2026-10-20, ET; the server plan records the full list):

- **D1:** Breenix's own copy-on-write B-tree filesystem with Btrfs's properties (atomic commits, metadata and data
  checksums with scrub, snapshots). Not the Btrfs format; recovery is through our own host tools.
- **S2:** filesystem code is architecture-independent where possible; iteration runs on the host harness and ARM64
  QEMU, and the R240 carries the acceptance proofs.
- **S4:** the ext2 partitions stay read-only after migration until two upgrades succeed on the new filesystem, and
  are then reclaimed.
- **D6:** the effort covers each target. x86-64 on the R240 leads, and ARM64 QEMU follows.
  The VM gets its own persistent install (S10), so the migration of section 6 runs there too.

**Clean-room sources:** CRC-32C (RFC 3720), SipHash-2-4 (Aumasson and Bernstein, 2012), SHA-256 (FIPS 180-4), GPT
(UEFI 2.10), FLUSH CACHE EXT (ATA ACS-3), pax (POSIX.1-2017), and Rodeh's reference-counted copy-on-write B-trees
(ACM TOS 3:4, 2008). No filesystem's or compiler's source is read.

## 1. Groundwork

### 1.1 The filesystem interface

**Today.** `fs/vfs/` is an unused stub. Outside `fs/ext2/`, 502 lines in 47 files name ext2, led by `syscall/fs.rs`
(115), `fs/namei.rs` (55) and `main_aarch64.rs` (43). Open files hold an ext2 `FileHandle` (`kernel/src/ipc/fd.rs:74`),
`namei::Mount` is `{Root, Home}`, and callers use ext2 guards directly (`read_inode` 39 times). 0 of 5 Tier-1 files
name ext2; the 2 Tier-2 mentions are comments.

**The trait.** `vfs::FileSystem: Send + Sync` is object-safe, and each method takes its own locks and returns
`Result<_, Errno>`. Inode numbers are `u64`.

| Group | Operations |
|---|---|
| Mount | `kind`, `root`, `statfs`, `sync`, `read_only`, `max_file_size` |
| Inode | `getattr`; `setattr` (mode, owner, times); `open` (pins the inode, returns `Arc<VNode>`) |
| Names | `lookup`; `readdir(dir, cookie, sink)`; `create(dir, name, NewNode)` for the seven file types; `link`; `remove(dir, name, Dir or NonDir)`; `rename(from, to, NOREPLACE or EXCHANGE)`; `readlink` |
| Data | `read(node, off, buf)`; `write(node, Offset or Append, buf)`; `resize`; `fsync(node, data_only)`; `writeback_pages(node, page, bytes)` |
| Xattrs | `xattr(ino, op)` (Breenix has no xattr syscalls yet) |

The VFS keeps paths, mounts, symlinks, `.` and `..`, and all credential decisions (D5: access checks, sticky
directories, chmod and chown rules, a new node's owner and setgid group). <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 1.1, not a measured result. -->

- **Inodes and open files.** ext2's `LiveInode` becomes the VFS `VNode` (mount, inode, incarnation, size, times,
  `MapState`); dropping the last handle does no I/O (`kernel/src/fs/ext2/live_inode.rs:2`). Open files hold an `Arc<VNode>`
  and a position or getdents cookie; directory entries cross as `DirEnt { ino, kind, name }`.
- **Mounts.** A mount table replaces `namei::Mount`; `/home` and the `/etc` and `/root` generation binds become
  mounts and bind mounts, including the shared directories defined in section 6, retiring `strip_home_prefix`,
  `is_home_path` and `Namespace`. Boot probes formats by magic.
- **mmap and fsync.** `MapState` moves into `VNode`; writeback calls `writeback_pages` (ext2: `write_mapped_range`;
  breenfs: joins the transaction). The lock order is filesystem, PROCESS_MANAGER, VNode table, MapState, frame ledger;
  faults never enter a filesystem (`kernel/src/memory/file_map.rs:27`). ext2's fsync is unchanged. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 1.1, not a measured result. -->
- **Fault injection.** `fs_fault_inject` becomes a trait wrapper, `FaultFs<F>`.

**Staged migration.** ext2 stays the only filesystem, so existing suites gate each stage. A guard,
`tests/fs_backend_boundary_structure.rs`, counts `fs::ext2` references outside `fs/ext2/`; each stage lowers its
ceiling, the last to zero. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 1.1, not a measured result. -->

| Stage | Moves | Gate (ARM64 QEMU and `tools/ext2-host-tests`) |
|---|---|---|
| 0 | `u64` inode numbers and `Errno` above ext2 | files-io, directories |
| 1 | The trait, `Ext2Adapter` and the mount table; conformance tests on ext2 (`tools/vfs-host-tests`) | host |
| 2 | Path resolution, mounts and binds | directories, files-io, processes |
| 3 | open, read, write, lseek, getdents, fstat, fsync, ftruncate | files-io, directories |
| 4 | mkdir, rmdir, unlink, link, symlink, rename, mknod, chmod, chown, utimensat, statfs | directories, files-io, ipc, networking (unix) |
| 5 | mmap and writeback | files-io, memory |
| 6 | Boot mounts, exec, procfs, Unix-socket names, test framework | each suite; guard at 0 |

### 1.2 The buffer cache

`block/cache.rs` replaces each mount's 512 KiB write-through `sector_cache.rs` with one cache for all devices. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 1.2, not a measured result. -->

- **Buffers**, keyed by (device, block), are Clean, Dirty(group), InFlight or Failed. Clean, unpinned buffers are
  evicted LRU within 1/8 of memory, capped to 1/8 of the smallest kernel heap
  (4–8 MiB charged budget, including buffer and index overhead). Pinned snapshots
  retain their charge. Waiters sleep BlockedOnIO; no I/O runs under PROCESS_MANAGER.
- **Misses** pass the owner's `verify` callback before caching (breenfs: CRC, address, generation), else EIO.
- **Write groups.** `Hold` groups (breenfs) are written only when submitted; memory pressure asks for a commit.
  `WriteThrough` groups (ext2) write synchronously, leaving ext2's crash behaviour unchanged.
- **Ordering.** `submit(group)` returns a `Batch` to wait on; `flush(dev)` waits for issued writes, sends FLUSH CACHE
  EXT and returns on completion. No later write reaches the device before that flush.

breenfs file data uses the VNode page cache: dirty data waits for its transaction and gets extents (up to 1 MiB) at
commit.

## 2. On-disk format

Little-endian and packed. A block is 4096 bytes, numbered from the partition start; a node is four blocks (16384
bytes); `total_blocks = floor(partition bytes / 4096)`.

| Blocks | Contents |
|---|---|
| 0–15 | Reserved for the storage record and boot use; breenfs does not write them |
| 16–19 | Superblock ring A, slots 0–3 |
| 20 … total−5 | Nodes and data |
| total−4 … total−1 | Superblock ring B, slots 0–3 |

**Checksums.**
- CRC-32C: reflected polynomial 0x82F63B78, initial value and final XOR 0xFFFFFFFF ("123456789" gives 0xE3069283).
- Superblocks and nodes checksum the bytes after their CRC field. Pointers repeat the node's CRC and generation, so a
  stale, lost or misdirected node write fails at the parent.
- Each data block's CRC sits in its extent's REF item (2.4).
- Names hash with SipHash-2-4 under the superblock key (key 00…0f, message 00…0e: 0xa129ca6149be45e5).

### 2.1 Superblock (one slot, 4096 bytes)

```
off size field
  0   8  magic "BREENFSS"
  8   4  csum: CRC-32C of bytes 12..4095
 12   4  csum_type = 1 (CRC-32C)
 16  16  fs_uuid
 32   8  generation (>= 1)
 40   1  ring (0 = A, 1 = B)
 41   1  slot = generation mod 4
 42   2  zero
 44   4  block_size = 4096
 48   4  node_size = 16384
 52   4  zero
 56   8  total_blocks
 64   8  compat     (unknown bits: mount)
 72   8  ro_compat  (unknown bits: read-only only; bit 0 = TRIM, set while some root holds a TRIM item)
 80   8  incompat   (unknown bits: refuse; v1 = bit 0, BASE)
 88  24  space_root (BlockPtr)
112   8  free_blocks
120   8  global_reserve (blocks)
128   8  next_root_id
136  16  dirhash_key
152  16  commit_time (i64 s, u32 ns, 4 zero)
168  16  mkfs_time
184   8  last_scrub_generation (0 = never)
192   8  last_scrub_errors
200  64  label (UTF-8, NUL padded)
264  32  writer (ASCII, e.g. "breenix 718994f6")
296      zero to 4095

BlockPtr (24): addr u64, generation u64, csum u32, level u8, 3 zero
```

### 2.2 Nodes and keys

```
Node header (48)                     Key (17): object u64, type u8, offset u64,
  0  8  magic "BREENFSN"               ordered by (object, type, offset)
  8  4  csum: CRC-32C of 12..16383
 12  1  tree (1 = FS, 2 = SPACE)     Leaf item header (21): key, data_off u16
 13  1  level (0 = leaf)               (from node start), data_len u16
 14  2  nitems
 16 16  fs_uuid                      Internal entry (37): key, child addr u64,
 32  8  addr (own block number)        child generation u64, child csum u32
 40  8  generation
```

Leaf item headers follow the node header in key order; payloads fill from the node's end without overlap; unused
bytes are zero. Internal nodes hold at most 441 entries, and entry *i*'s key is ≤ each key in child *i* and greater
than each key in child *i−1*. Payloads are at most 6144 bytes; trees are at most 8 levels deep. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.2, not a measured result. -->

### 2.3 The filesystem tree (one per root)

| Type | Key (object, type, offset) | Payload |
|---|---|---|
| INODE 0x01 | (ino, 0x01, 0) | 128-byte inode |
| DIR_ENTRY 0x10 | (dir, 0x10, SipHash(name)) | records; several only when names collide |
| DIR_INDEX 0x11 | (dir, 0x11, index ≥ 2) | one record; readdir order and cookie |
| EXTENT 0x20 | (ino, 0x20, byte offset, 4 KiB aligned) | 24-byte extent |
| INLINE 0x21 | (ino, 0x21, 0) | symlink target, 1–4095 bytes |
| XATTR 0x30 | (ino, 0x30, SipHash(name)) | records: `name_len u8, value_len u16, name, value` |
| ORPHAN 0x40 | (0xFFFF_FFFF_FFFF_FF00, 0x40, ino) | empty |
| TRIM 0x41 | (0xFFFF_FFFF_FFFF_FF00, 0x41, ino) | `size u64`: the file's size; extents at or past it rounded up to 4 KiB await trim batches |

```
Inode (128)                            Directory record (10 + n)
  0  4 mode (st_mode with setuid,        0 8 child ino
       setgid, sticky)                   8 1 kind: 1 reg, 2 dir, 3 chr, 4 blk,
  4  4 nlink                                 5 fifo, 6 sock, 7 symlink
  8  4 uid         12 4 gid              9 1 name_len (1..255)
 16  8 size                             10 n name (no '/' or NUL; not . or ..)
 24  8 nblocks (blocks mapped)
 32  8 parent (dirs; root: itself)     Extent (24)
 40  8 rdev                              0 8 phys_start (block)
 48  8 next_index (dirs; from 2)         8 4 phys_len (blocks of the REF)
 56  8 created_generation               12 4 extent_offset (blocks into it)
 64 12 atime (i64 s, u32 ns)            16 4 num_blocks (>= 1)
 76 12 mtime     88 12 ctime            20 4 flags = 0
100 12 btime    112 16 zero
```

The root directory is inode 2; other inode numbers start at 16 and are not reused within a root. Directories store
no `.` or `..` (`..` is `parent`), and their size is their entry count. Holes have no extent; bytes past `size` in a
file's last mapped block are zero. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.3, not a measured result. -->

### 2.4 The space tree (one per filesystem)

| Type | Key | Payload |
|---|---|---|
| REF 0x80 | (start block, 0x80, length) | `refcount u32`, `kind u8` (1 FS node, 2 space node, 3 data), `3 pad (0)`, `alloc_generation u64`; data adds `length × u32` CRC-32C |
| DEAD 0x83 | (node addr, 0x83, 4) | empty |
| ROOT 0x90 | (0xFFFF_FFFF_FFFF_FF10, 0x90, root id) | below |
| FREE 0x81 | (0xFFFF_FFFF_FFFF_FF20, 0x81, start) | `length u64` |
| PENDING 0x82 | (0xFFFF_FFFF_FFFF_FF30, 0x82, start) | `length u64, released_generation u64` |

```
Root (65 + n)
  0 24 root (BlockPtr to an FS tree)     48 12 ctime
 24  8 next_inode                        60  4 flags: bit 0 READ_ONLY
 32  8 source_root (0: created empty)    64  1 name_len (1..255)
 40  8 created_generation                65  n name
```

Data REFs cover 1–256 blocks and node REFs 4. DEAD marks an unreferenced FS node whose children still count as
referenced. Free space has its own key range, so a mount reads only FREE and PENDING items.

### 2.5 Transactions, commit and recovery

Each modifying syscall belongs to exactly one in-memory transaction, closed by fsync-class calls, after 5 s, at 64
MiB of dirty data, or under reservation pressure. A node written by an earlier transaction is never
changed: the first change copies it and its ancestors to new addresses. Copying a node with refcount
1 releases the old copy, and copying a shared node decrements it and increments each child (for a leaf, each data
extent its EXTENT items name). <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.5, not a measured result. -->

**At rest.** The 5 s alone commit nothing on a volume without a change: no dirty data, no time of access to store, and
no work that a publication does. Two empty generations follow the last change, because the blocks that it released are
free from the second one on. A read that relatime does not store is no change.

**Dirty admission.** A mount's dirty pages plus the private data of the generation being published stay within 8 MiB,
one eighth of the smallest kernel heap. When the open transaction passes half of that, a write asks for a commit
(memory pressure); when the total would pass the full budget, the writer waits for a generation to complete. A write larger
than half the budget is admitted in parts of at most half the budget, each admitted as above; from its first part to
its last the file is held, so other writes and size changes of that file wait and the write stays atomic with respect
to them. A part is admitted alone once the mount has no other charged bytes. A frozen generation's pages stay charged,
and readable, until it is installed, or until the next generation's replay completes when that generation changed
while it was frozen; preparation drains them into its private extents, and a generation's private buffers are freed
once it is durable. <!-- claim-lint:ok: Normative admission contract set by E24 coordinator ruling line 309 (C3), amended for the frozen-generation commit by ruling lines 597 and 601 and the x11c review (ledger 604). -->

**Reuse rule.** A block released by commit *G* is not overwritten until superblock *G+1* is durable. It becomes
PENDING with `released_generation = G`, and transaction *T* may allocate PENDING blocks with
`released_generation ≤ T−2` (converting them to FREE). So the last two durable commits stay intact while a commit is
written.

**Free space in memory** (audit R13; no format change). A mount keeps an index of the FREE items by start and by
length, read once when it opens and carried from each settled transaction to the next, so no allocation walks FREE on
disk. An allocation takes a range from the index and settlement removes exactly that range from its FREE item. File
data aims at the block that continues the file's preceding extent, else the end of the mount's last data
allocation: the range at the goal, then the nearest fitting range after it, then before it, each within 16 ranges;
otherwise the smallest range that fits. A node aims at the end of the mount's last node allocation: the range at that
goal, then the nearest range of at least 64 blocks after it, then before it, each within 16 ranges, then the smallest
such range, then the smallest range that fits. That goal applies only to the mounted, exposed writer's
publications. Recovery (below-R0 certification and its trials, and mount-time orphan reclaim) places each node in
the smallest range that fits, so its placement depends only on the durable free index (DEV-271). On a volume that no
such schedule restores, the certification's second attempt places a node where it costs exactly one node unit now and
once every PENDING run is FREE, so that a release still joins the runs beside it (#3576, step 6 of Recovery below).
A node is always the first node of its range, so one commit's copies are written together and their space edits stay in the same SPACE leaves (DEV-264(3)). FREE is used before PENDING; only when nothing fits does the
transaction's eligible PENDING become allocatable. Each count change to one REF in a transaction folds into one
delayed reference head that settles as a single REF edit, and matching increments and releases edit nothing. A
generation's releases are written as coalesced PENDING runs, one item per run of adjacent blocks. The mount remembers
the runs it wrote per generation and promotes them at *G+2* by key; PENDING found on disk at mount is promoted by a
scan of at most 64 records per batch, so the memory held for PENDING is those runs and one batch. <!-- claim-lint:ok: normative R13 design; tools/breenfs-host-tests/src/free_space.rs checks the edit and heap bounds, and txn.rs check_space_state compares the index with FREE after each host settlement. -->

**Frozen-generation commit** (E24 coordinator ruling lines 597 and 601; no format change). One generation is in
flight at a time, and the next publication waits for its install. The mount exclusion is held in exactly two short
sections per publication, each a constant number of pointer, map and queue moves:
- *Freeze* closes the open generation *G*. The receipt boundary moves here: fsync waiters registered earlier wait
  for *G*, later ones for *G+1* (one list swap). *G*'s transaction maps (private nodes, counts, allocations) move
  whole into one immutable layer; its dirty pages, deferred touch notifications, changed-inode set and grants move
  whole into *G*'s publication. *G+1* opens at once, with empty maps, as a scratch fork of *G*'s frozen view: it
  allocates no real block while *G* is in flight, so no block is handed out twice, and admission keeps counting
  *G*'s grants with *G+1*'s until install (2.8 unchanged). *G*'s frees enter PENDING at *G* by the reuse rule.
- *Preparation* runs on frozen *G* without the mount exclusion and may yield anywhere: apply *G*'s touches, drain
  *G*'s pages into private extents, reclaim orphans, reap, steps 1-2 below, build *G*'s next view, and step 3-6's
  writes. Its edits go to maps above the frozen layer, which *G+1* does not read.
- *Foreground* reads look newest first: *G+1*'s pages, then *G*'s frozen pages, then *G+1*'s Files view (the
  frozen *G* tree plus *G+1*'s changes). A write to a page that only *G* holds copies it into *G+1*; a truncation
  in *G+1* hides *G*'s pages past the new end once its shrink succeeds. *G+1* records each
  change to its Files view. A touch that read *G* as the open generation and records after *G* froze also
  records into *G+1*'s slot, so the next fsync carries it.
- *Install* swaps the published view to *G*, drops the frozen layer's reference and hands *G*'s next view to
  *G+1*. It also retires *G*'s grant total in the ledger: the installed free count already excludes *G*'s
  allocations, so admission stops charging those grants. If *G+1* recorded no change, the next view becomes
  *G+1*'s view in the same swap. Otherwise each later holder of the exclusion replays a bounded share of *G+1*'s
  record onto it, at most eight replayed changes or refreshed inodes per hold, oldest first and with identical
  results. Until the record is empty *G+1* keeps its scratch view and readers keep *G*'s pages; the commit worker
  drops the replaced view and pages outside the exclusion, and the next freeze waits for the replay and the
  refresh. After the exclusion, the worker wakes *G*'s receipts and then releases *G*'s grants. Clean data-cache
  entries for the blocks *G* allocated are retired in preparation, before step 3, while no view can name those
  blocks; retired after install, a stale entry could fail a reader's CRC check of *G*'s data.

**Commit of *G*** (each mount's `breenfs-commit` kthread, on frozen *G*):
1. Apply the deferred refcounts, releases, PENDING conversions and ROOT updates to the space tree until nothing
   changes. This ends because a node is copied at most once per transaction. *G+1* opened at freeze. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.5, amended by E24 coordinator ruling lines 597 and 601; not a measured result. -->
2. Fill node headers bottom-up (address, generation *G*, CRC).
3. Write *G*'s nodes and data, in any order, and wait for completion.
4. FLUSH.
5. Write superblock *G* to slot *G mod 4* of rings A and B.
6. FLUSH. *G* is durable, and its fsync waiters succeed.

A failure in steps 3–4 issues no superblock write. A failure in step 5 or 6 issues no further write of any kind
(no erasure attempt). Either way, the commit and every fsync waiter of *G* receive EIO, and the mount latches
read-only so no later commit can run on it. *G−1* stays intact under the reuse rule. Superblock *G* sectors already
issued may survive: step 4 flushed its nodes and data, so recovery may choose *G* if its roots validate, or *G−1*
otherwise. EIO from fsync leaves the outcome unknown, as POSIX permits. <!-- claim-lint:ok: Normative contract from docs/fs/breenfs-design.md section 2.5, corrected by E24 coordinator ruling line 183. -->

**Recovery** reads the eight slots.
1. A slot is valid when its magic, CRC, `csum_type`, sizes, ring, slot (= generation mod 4), incompat bits and
   `total_blocks` (fits the partition) check out.
   Ring B is the last four blocks of the volume. An image copied to a larger partition leaves the volume smaller than
   the partition. Ring A's newest valid slot then says how many blocks it has. Without a valid slot in ring A, the valid
   copies for ring B in the partition's last four blocks do: those of a volume that fills its partition, or one that an
   older kernel left there for a smaller volume, of which only `total_blocks` is used. Without either there is no
   valid slot, and the mount is refused, though the ring B of a smaller volume can be whole. Nothing is written after
   the end of the volume.
2. Valid slots that disagree on `fs_uuid` refuse the mount. So does a volume smaller than its partition if one of the
   partition's last four blocks cannot be read, or has a valid copy for ring B with another `fs_uuid` or `total_blocks`:
   recovery would take that volume for this one if ring A were lost.
3. *M* is the highest valid generation whose space root, and whose ROOT tree roots written in that generation, match
   their pointers (magic, CRC, address, generation, level, uuid, tree).
4. A CRC-valid slot rejected for out-of-bounds journal fields or a missing or invalid journal REF is logged with its
   generation. If a usable checkpoint survives, recovery mounts it read-only before any slot repair or reclamation.
5. A writable mount zeroes valid slots above *M*, writes *M*'s superblock to the slot of *M* in any ring where that
   copy is missing or invalid, and flushes, before its first commit. A read-only mount changes nothing on disk. <!-- claim-lint:ok: Normative recovery contract in docs/fs/breenfs-design.md section 2.5, authorized by E24 coordinator ruling line 217 for #3020. -->
6. A volume with one root needs a small stock of free nodes to be changed safely, R0 (1 to 4 MiB at the usual tree
   heights). Below it, recovery first looks for a schedule of cleanup commits that restores R0, without a write: each
   promotes releases that the reuse rule allows, frees a batch of a deleted file, or reaps a node. The first attempt
   takes releases in address order and accepts no step that lowers the stock. The second takes the releases
   that add the most nodes first, and may spend free nodes on a step whose own releases return them later. A schedule
   depends only on the durable cut, so a power cut between two of its commits leaves a volume that recovers again. With
   no schedule the volume is mounted read-only, nothing is written to it, and the log says so (2.8). <!-- claim-lint:ok: tools/breenfs-host-tests/tests/recovery_space.rs a_volume_below_r0_keeps_the_run_a_release_joins and a_volume_below_r0_spends_free_that_a_deleted_file_repays cut the power on the way; src/recovery_step.rs single_root_below_floor_without_a_schedule_mounts_read_only. -->

On a v1 volume, orphan reclaim, pending trims (TRIM items) and DEAD reaping resume without journal replay. Image writers write all eight slots, zeroing
unused ones, so a stale superblock from an earlier image never wins. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.5, not a measured result. -->

**fsync.** `fsync`, `fdatasync`, `syncfs`, `sync`, `msync(MS_SYNC)` and `O_SYNC`/`O_DSYNC` writes return after step
6. A crash recovers exactly one commit's state, no earlier than the last acknowledged fsync. That is stronger than
POSIX: syscalls are all-or-nothing, and write-then-rename cannot leave an empty file. After a failed commit, fsync
returns EIO. Mapped pages are copied to a bounce buffer before checksumming. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.5, not a measured result. -->

### 2.6 Snapshots

A snapshot is a ROOT item that points at another root's tree root and increments its refcount; without `READ_ONLY`
it is a writable clone. Deletion removes the ROOT item and decrements the tree root; a node
reaching zero becomes DEAD. The reaper takes one DEAD node per step, decrements its children or named extents (nodes
reaching zero become DEAD, extents PENDING), then makes it PENDING. Each commit is consistent mid-deletion, so
deletion is O(1) to request and resumes after a crash. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.6, not a measured result. -->

A create, the delete of the last snapshot, and the attach of a staging tree need a moment at which the volume is as it
was last written out. When other programs have changed it again after each of three tries, the request holds their changes back until it is done,
so it ends however busy they are. To them that is a slow write: no call is refused, only reads made meanwhile leave no
access time. <!-- claim-lint:ok: tools/breenfs-host-tests/src/busy_snapshot.rs a_snapshot_or_attach_request_ends_while_others_write. -->

The snapshot wire interface uses `SNAPSHOT_CREATE`, `SNAPSHOT_DELETE` and `SNAPSHOT_STATUS` ioctls on a file in the target mount. Create requests name a root and set `READ_ONLY` for a snapshot or clear it for a writable clone; delete names the root to remove. Status reports the mounted root ID and flags, root count and remaining DEAD nodes. Mount data `root=NAME` selects a named root; absent mount data selects the default root. The `breenfs snapshot` command exposes create, clone, delete, status and wait; wait polls until no DEAD nodes remain.

A running writer can serve one writable clone beside its booted root and the default tree, for a paired deploy (docs/metal/paired-generations.md 3). `mount("root-volume", dir, "breenfs", 0, "root=NAME")` by root attaches the named root as the writer's staging tree, whose in-memory inode numbers carry the tag `1 << 62`, and binds it over `dir`; unmount commits it and detaches it, and an attached root cannot be renamed or deleted. The attachment has no on-disk record. `ROOT_EPOCH` reads a count of the changes the booted tree admitted since the mount; `ROOT_FREEZE` makes each later booted-tree change return `EROFS` and returns that count; `ROOT_THAW` clears the freeze. `ROOT_FREEZE` returns `EBUSY` while a booted-tree file has a writable shared mapping or unwritten mapped stores, and while it holds, a writable shared mapping of a booted-tree file, or `mprotect` adding write to one, returns `EBUSY` (ruling DEV-44). The epoch and the freeze are in memory only.

### 2.7 Scrub

A `breenfs-scrub` kthread (ioctl-controlled) walks REF and DEAD items in address order at up to 50 MB/s,
re-descending from the current root each batch, and checks node and data CRCs. While the disk is otherwise idle, a
batch reads up to 64 KiB, and data blocks that lie side by side in one request; it also makes up for up to 5 ms of late
wakes. Once anyone else has used the disk since the last batch, a batch reads at most one node's 16 KiB and the next one
starts 4 ms later, until a batch and its pause go by without them. A run that the device cannot read is read again block
by block, to name the bad ones. The next commit records
`last_scrub_generation` and `last_scrub_errors`; `breenfs-extract owners <block>` names affected files. Reads verify
too: bad data returns EIO, and a bad node returns EIO and turns the mount read-only. So does a bad data block that the
writeback of a mapping needs, for the rest of a file's last block. What other files have pending by then, stores through
mappings included, is written out first, in one last checkpoint that leaves out optional cleanup; new changes get EROFS
from the start. A checkpoint under way that meets a bad node in such cleanup, or for a file time that waited, is prepared
once more without it. If a checkpoint needs the bad node itself, the pending changes are lost, as after any failed
commit. v1 keeps one copy, so it detects without repairing; incompat bit `META_DUP` is reserved for duplicated metadata.

### 2.8 ENOSPC reservation

Before changing anything, an operation reserves its data blocks, its paths' FS-tree nodes not yet copied in this
transaction, and one split per level. The transaction also holds space-tree nodes for its space-item changes (three
per allocated node or extent), at most min(changes × (space height + 1), 2 × space nodes + space height). Copying a
node that another root or a DEAD node also references takes one reference to each of its children or extents, three
changes each (2.6). While a DEAD node exists, or the edited tree has a source root or is another root's source (or
some root's source was deleted), an operation counts those for each node it may copy, at most 441 references a node, so
a writable clone's first edits are funded (ruling DEV-50; before it, the R240's first create in a populated clone
latched its writer read-only with ENOSPC). A tree from SNAPSHOT_EMPTY that no root names as its source is not charged:
only a snapshot shares FS nodes, so another root alone does not make a tree shared (#3290 review). A failed reservation returns ENOSPC with
nothing changed. A commit that runs out of space is a bug: the mount turns read-only and the harness fails. Each place
that turns a mount read-only is in [breenfs-read-only.md](breenfs-read-only.md).
Every write reserves, so neither the nodes of a generation's dirty pages nor their stretches are counted from the start for
each: the generation keeps both and a page changes them where it lands (`breenfs/dirty.rs`, `Stretches`).

**The room kept back** is one amount, K, with three uses. New data and new names stop when K is all that is free. A
change that gives back what it takes may go on to K/2: a write over blocks that the file alone holds, new attributes,
a rename, and a mapped page's writeback. What makes room may use the rest: unlink, rmdir, truncation, xattr removal,
and the deletion of a snapshot. K is `global_reserve` (total/200, clamped to 16 MiB–1 GiB), or twice R where a volume
with one root needs more (R is below; it grows with the height of the trees). Whether the file alone holds a run
follows from its reference count and, beside a snapshot, from the generation of the leaves that name it: a leaf newer
than the newest snapshot is in one tree only. Blocks that a snapshot shares are new data when they are written over.

**A write in place on a full volume** has to give its old blocks back, or a rewritten file would grow. A run of up to
256 blocks has one REF, which goes with its last item. So the drain of a generation that froze with no room for new
data splits each run that it replaces a part of: each piece that is still mapped gets a REF of its own, and the blocks
between them go to PENDING. New runs then take the smallest free range that holds them, and the ranges that
hold a node stay whole.

**Who waits.** An operation without room waits for what is on its way back: for the generation that is being published,
for the open one, once, because deletes in it are not PENDING yet, and then, if PENDING covers what is short, for the
commit that makes it FREE. After that the volume is full, and the answer is ENOSPC. Other writers can have the next
generation published each time that it looks again, so from its first refusal it waits for eight commits at most before
it makes that decision on what it finds. There are two exceptions: a cut that goes on in batches still gives room back,
and a change in place waits on while others like it hold the room and go on ending. A signal that ends the process ends
each of these waits. A write of several pages that does not fit as a whole takes the part that fits, and the write
returns its length. The part ends where a node could begin, because room is counted in ranges that hold a node. A file written into the room
of another of its size, on a volume that is full, can fall short by a few of those: the trees grow and shrink by nodes.

**What statfs says.** `f_bfree` is FREE plus the PENDING that the next two commits free, or without PENDING while a
reader keeps an older generation. `f_bavail` is that less K, the outstanding reservations, the free ranges too
small for a node, the same part of each PENDING range (on a volume with one root, where room is counted in nodes), what
those two commits take of the PENDING for their own copies of the SPACE tree, and what the next small change reserves
beside its data: the worst case, in both trees, for the first bytes of an empty file or for a new name. So as long as it is above 0, a new name or the first 4 KiB of an empty file fits. A request that the scratch view
of a publication refuses is decided on the trees that the publication leaves, where it reserves less. A write of several
pages reserves more than a small one, so `f_bavail` can be a little above 0 when one is refused. When the open
generation deleted a mebibyte or more, or a cut goes on in batches, statfs publishes first, so a delete shows at once.
Blocks that a snapshot holds are in neither. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.8, not a measured result. -->

**A volume that is almost full** still deletes files. On a volume with one root, an operation that frees space is
settled on a private copy when its worst-case estimate does not fit, and it is admitted when the result keeps R0
(2.5), the stock that the next writable mount needs. A file too fragmented to go in one commit is deleted in batches
after its name is gone. An operation whose blocks all wait for later, such as the unlink of a file that is still open,
has to keep a larger stock (R, 11 to 33 MiB at the usual tree heights), and returns ENOSPC with nothing changed below
it: close the file, or delete other files first. <!-- claim-lint:ok: tools/breenfs-host-tests/src/recovery_step.rs single_root_between_the_floors_deletes_a_closed_file. -->

**A file with very many extents** is read, written, cut, and removed with a bounded part of its map in memory. The
kernel keeps the whole maps of the files in use up to 1 MiB in all, and looks up the items of a file whose map is larger
in the tree for each run of a read or a write. A cut or a removal that is too large for one commit goes on in batches, one in each
commit: 1000 extents, or 250, 60, or 16 where the free blocks or the memory do not allow more. <!-- claim-lint:ok: tools/breenfs-host-tests/src/many_extents.rs a_file_of_any_number_of_extents_reads_writes_punches_cuts_and_goes. -->

A volume that mounts read-only for want of space (2.5, Recovery, step 6) can be read, and its log line says why.
Nothing on it can be deleted, since even a delete needs free nodes to be safe. Copy its files to another volume, make
the volume again, and copy them back; for the volume of the root filesystem, do it from another root. The kernel refuses
a change of a volume with one root that would leave less than R0, so a volume gets there from an older kernel, or from
an image that was written almost full.

### 2.9 Limits, features and versions

| Quantity | Limit |
|---|---|
| Block, node | 4096, 16384 bytes (fixed in v1) |
| Filesystem | 64 MiB to 2^48 blocks |
| File | 2^63 − 4096 bytes |
| Name, symlink target, xattr name, xattr value | 255, 4095, 255, 4096 bytes |
| Refcount | 2^32 − 1 (overflow: EMLINK) |
| Inode numbers, root ids | 64-bit, not reused |

The feature masks are the version; v1 sets incompat bit 0, and ro_compat bit 0 (TRIM) while some root holds a TRIM item, so a writer that predates TRIM mounts read-only. A change a v1 reader would misread takes a new
incompat bit; new superblock fields use the zero area behind a bit; the checker and extractor refuse unknown incompat
bits. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 2.9, not a measured result. -->

`breenfs-mkfs` puts an 8 MiB journal in a new volume unless given `--no-journal`. Existing v1 volumes remain
writable in v1. To convert one in place, take the image offline and run `breenfs-convert IMAGE`, which requires an
8 MiB contiguous free extent. Conversion is one-way. A kernel predating PR #3604 rejects journalled slots. If a v1
checkpoint still survives and the older kernel mounts it writable, recovery erases the journalled slots and loses
the commits made since conversion.

## 3. Invariants

The writer keeps these at each commit; `breenfs-check` reports violations by number. Abandoned slots and nodes under a
quarter full are only warnings.

**Superblocks.**
- **S1** Slots are valid or invalid by 2.5's test; ring B's position follows from `total_blocks`.
- **S2** Valid slots share `fs_uuid`; a generation's A and B copies differ only in `ring` and CRC.
- **S3** *M* is recovery's choice; valid slots above it are abandoned.
- **S4** `free_blocks` is the sum of FREE lengths; `next_root_id` exceeds each root id; `global_reserve` follows 2.8.

**Nodes.**
- **N1** Each BlockPtr's addr, generation, CRC and level match its node, as do the node's CRC and uuid; ROOT items
  lead to FS trees and `space_root` to SPACE.
- **N2** A child's generation is ≤ its parent's; all generations are ≤ *M*. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 3, not a measured result. -->
- **N3** Levels fall by one to 0; height ≤ 8; only a root leaf may be empty.
- **N4** Keys strictly increase within a node and stay inside the parent's bounds (2.2).
- **N5** Payloads lie inside the node, do not overlap and are ≤ 6144 bytes; unused bytes are zero; internal nodes
  have ≤ 441 entries. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 3, not a measured result. -->
- **N6** Each tree holds only its own item types; fixed-size payloads have their exact size.

**Space.** L is the set of nodes reachable from `space_root`, ROOT items' roots and DEAD nodes, once per address.
- **A1** Blocks 0–19 and ring B are reserved; each other block lies in exactly one REF, DEAD, FREE or PENDING extent.
- **A2** No two FREE extents are adjacent.
- **A3** Each non-DEAD node in L has a REF of length 4 and matching kind. Each EXTENT names a data REF of the same
  start and length; data REFs cover 1–256 blocks.
- **A4** refcount(X) equals the references to X from `space_root`, ROOT items, internal entries of nodes in L, and
  EXTENT items in leaves in L (one per item).
- **A5** No REF has refcount 0; space nodes have refcount 1; nothing references a DEAD node. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 3, not a measured result. -->
- **A6** PENDING `released_generation` values are ≤ *M*.

**Checksums.**
- **C1** A data REF holds `length` CRCs; in full mode each data block matches its CRC.

**Filesystem trees**, per root:
- **F1** Inode 2 is a directory and its own parent.
- **F2** Each object except the orphan object has an INODE item at its lowest key.
- **F3** DIR_ENTRY records sit in directories, have valid names unique per item at offset SipHash(name), and name
  existing inodes of matching kind.
- **F4** Per directory, DIR_INDEX and DIR_ENTRY records correspond one to one; indexes lie in [2, `next_index`).
- **F5** A non-directory's nlink equals the entries naming it, and is 0 only with an ORPHAN item. A directory's nlink
  is 2 plus its subdirectories; each directory but inode 2 is named by exactly one entry, in its `parent`.
- **F6** Every directory's parent chain reaches inode 2. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 3, not a measured result. -->
- **F7** A regular file's extents are aligned, disjoint and start below `size` rounded up to 4 KiB, with
  `extent_offset + num_blocks ≤ phys_len` and flags 0; `nblocks` is their sum. In full mode, bytes past `size` are
  zero. A file with a TRIM item, whose `size` the item records, may also hold extents at or past that size rounded up to
  4 KiB; they await trim batches, count in `nblocks` and keep the bytes they had. While any TRIM item exists, M sets ro_compat bit 0. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 3, not a measured result. -->
- **F8** A symlink has one INLINE item of length `size` and no extents. Directories, devices, FIFOs and sockets have
  neither; only directories have nonzero size (their entry count).
- **F9** Xattr names are unique, at offset SipHash(name), within limits.
- **F10** Inode numbers are below `next_inode`; ROOT names are unique and valid; `mode` holds one of the seven types.

**Writer rules**, invisible in an image, are checked by the harness at the device.
- **W1** No write targets a block live in either of the last two durable commits.
- **W2** A superblock is written only after its generation's writes have completed and been flushed.
- **W3** A superblock is durable only after the flush that follows it.

## 4. Host tools

`kernel/src/fs/breenfs/` is `no_std` and architecture-independent; `tools/breenfs/` builds it on the host, as
`tools/ext2-host-tests` does for ext2.

- **`breenfs-mkfs`** runs the kernel's writer on an image file. `--populate DIR` replaces `mke2fs -d`; `--uuid`,
  `--time` and `--hash-key` make images reproducible; `--extents` lists only the ranges to write, plus both rings.
- **`breenfs-check [--full] IMAGE`** is independent of the writer. Another author writes it from sections 2–3, sharing
  only CRC-32C and SipHash, which are tested against the published vectors.
  - Exit codes: 0 clean, 1 warnings, 4 errors, 8 unreadable.
  - Each invariant has a hand-built image that violates it.
  - It also builds as a Breenix program.
- **`breenfs-extract IMAGE ls|cat|dump|manifest|tar|owners`** reads any root or generation through the kernel's
  reader. `--salvage` rebuilds from valid nodes carrying the uuid and flags files failing CRC checks.
  `scripts/suite-verdict.py` uses `dump` for breenfs diskChecks, as it uses debugfs for ext2.

## 5. Crash testing

**Host harness** (`tools/breenfs-host-tests`):
- **Recording device.** A `BlockDevice` logs writes and flushes and fails the run the moment W1–W3 break.
- **Crash images.** At each flush boundary: the durable image plus every subset of the writes issued since, when
  there are at most 12. Otherwise every prefix, every single omission and 4,096 random subsets. Torn variants keep a
  random prefix of a block's 512-byte sectors, the rest old or garbage. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 5, not a measured result. -->
- **Acceptance.** Each image recovers, passes `breenfs-check --full`, and equals the model after a commit between the
  last fsync-acknowledged one and the last whose superblock write was issued.
- **Model.** A reference POSIX model runs the same random streams (create, sparse write, truncate, link, unlink,
  rename, mkdir, rmdir, symlink, setattr, xattrs, fsync, remount, snapshots, fill to ENOSPC and delete) and is
  compared after every operation and crash. Failing seeds are minimized into regression tests. A fixed-seed corpus
  runs in `cargo test`; `breenfs-torture --seeds N` produces coverage-bounded evidence (E24 coordinator ledger line 267). <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 5, not a measured result. -->
- **Corruption.** Bit flips in committed images yield errors, never panics, and the checker names the block. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 5, not a measured result. -->

**R240 power cuts, on the test root only.** Test boots get only the test root's GUID, so the fence protects system
and home, which are copied off the machine first.

- **Writer.** A `breenfs` suite case runs a seeded stream, appending each operation's sequence number to `/crash/log`
  in the same transaction and printing `FSYNC <seq> <sha256 of model state>` after each fsync. The kernel reports
  the drive's write-cache setting.
- **One cycle**, under one lease:
  1. A suite boot runs on a breenfs test root.
  2. The BMC cuts power 5–90 s into the stream.
  3. A cold readback uploads the partition; `breenfs-check --full` passes, and the tree equals the model replayed to
     `/crash/log`'s last sequence, which is ≥ the last printed `FSYNC`.
  4. A new no-restage boot recovers the partition in the kernel, runs the guest checker and continues.
- **Aimed cuts.** The fault-test feature `breenfs_commit_window` holds a commit for 2 s after node writes, after the
  first flush, or between rings.
- **Bit flips.** `breenfs_corrupt_inject` flips a data bit, then a node bit: reads return EIO, scrub and the checker
  name the block, and the node flip turns the mount read-only.
- **Proposed evidence:** 12 cycles (8 random, 4 aimed) with 0 acknowledged sequences lost.

## 6. Migrating the persistent install (S4)

1. **Layout.** `install-persistent --add-breenfs` adds GPT entries 5 and 6 after partition 4 (64 GiB breenfs system,
   256 GiB breenfs home, two new type GUIDs). The stub writes both GPT copies and the `breenfs-mkfs --extents` images
   with read-back, before any kernel runs.
2. **Intent format 3** adds `mount <guid> <path> ro|rw` lines, with at most two writable fence ranges.
3. **Migration boot.** The migrator runs from the test root; the ext2 partitions mount read-only and the breenfs pair
   writable. `/sbin/persistent-migrate`:
   - copies the current generation's OS (`/bin /sbin /usr`, including `/usr/share/factory/etc`) and mount points
     into root `gen-<id>`; `/etc` and `/opt` are shared state, not generation contents;
   - copies the active machine state from `/.breenix-shared/{etc,var,opt,srv,tmp,run}` into a shared root
     exposed as `/.breenix-shared` on the breenfs system partition, outside `gen-<id>` (S8 and
     [the users layout](../users/design.md#4-the-standard-filesystem-layout)); copies the existing shared
     `/root` separately. A legacy source must first receive the users layout migration; do not seed accounts,
     host keys or policy from a generation's factory defaults;
   - copies `/home`, including `/home/operator` (S7);
   - preserves bytes, owners, modes, times, symlinks, hard links, devices and FIFOs; all-zero 4 KiB runs become
     holes; <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 6, not a measured result. -->
   - writes a manifest per side (hex path, type, mode, uid, gid, link group, size, mtime, SHA-256), and prints
     `[migrate] manifests equal` only on a match.
4. **Host check.** On a cold readback of all four partitions, debugfs (an independent ext2 reader) and
   `breenfs-extract` (after `breenfs-check --full`) build the two manifests, which must match. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 6, not a measured result. -->
5. **Cutover.** Only then is `NEXT` built with the breenfs GUIDs and `userland <id>` naming `gen-<id>`. A failed
   verification boot rolls back automatically (D3). The persistent mount layout is:

   | Source | Persistent path |
   |---|---|
   | System root `gen-<id>` | OS tree (`/bin`, `/sbin`, `/usr`) and mount points |
   | System shared root `/.breenix-shared/{etc,var,opt,srv,tmp,run}` | Bind each directory at `/etc`, `/var`, `/opt`, `/srv`, `/tmp`, `/run`, respectively |
   | System shared root for root's home | `/root` |
   | Home partition root | `/home` (nosuid,nodev) |

   Mount shared state before running the users design's `etc-reconcile`, then start services. Reconcile
   generation defaults from `/usr/share/factory/etc` into shared `/etc`, preserving machine-owned accounts,
   shadow entries, SSH host keys and admin policy. Upgrades and breenfs generation rollbacks keep these binds
   and the same shared state; selecting an older breenfs generation must not restore old credentials. The frozen ext2 rescue boot below
   uses the pre-migration accounts and keys instead.
6. **Rollback.** The ext2 copy stays frozen and never mounts writable (S4). PREVIOUS becomes the migrating commit
   with both ext2 partitions read-only and a RAM-disk breenfs for `/tmp` and `/run`, a rescue boot with every file
   readable over SSH. Making ext2 writable again is an operator action. <!-- claim-lint:ok: Normative breenfs design requirement from docs/fs/breenfs-design.md section 6, not a measured result. -->
7. **Upgrades on breenfs.**
   - The installer fills root `<id>.new` and renames it `gen-<id>` in one transaction.
   - `home` is snapshotted read-only before each upgrade.
   - Shared `/tmp` is emptied at boot (mode 1777); shared `/run` is emptied by init before services start
     (mode 0755). Their backing directories stay in `/.breenix-shared`, outside generations. `/var/tmp`
     remains in shared `/var` and is not cleared by this boot cleanup.
   - Reclamation (#2117) deletes roots no slot names.
8. **Reclaim.** After two upgrades verified on breenfs, a stub boot removes GPT entries 3 and 4.

## 7. The filesystem effort's milestones

QEMU means ARM64 QEMU; R240 acceptance is a metal landing gate. Each milestone's measure in
`docs/efforts/path.json` is one or two categories of the `filesystem` suite, which has no cases yet: each category's
cases arrive with the lane that implements it. "Evidence" is what those cases and the lane's landing evidence check.
Categories whose evidence is a machine event (a power cut, a migration, a reclaim boot) are host-driven records, as the
SDK suite's host cases are.

| # | Milestone | Measure (`filesystem` suite) | Evidence | Iterate | Accept |
|---|---|---|---|---|---|
| 1 | `fs-interface` | `interface` | Guard at 0; files-io, directories, memory, processes, ipc, networking (unix) | host, QEMU | R240, each suite |
| 2 | `buffer-cache` | `buffer-cache` | Recording-device ordering tests; files-io, directories | host, QEMU | R240, each suite and a cold readback |
| 3 | `format` | `format` | Format doc; mkfs images pass the checker; violating images refused | host | host |
| 4 | `read` | `read` | A host-built disk matches its manifest | host, QEMU | QEMU |
| 5 | `write` | `write` | Model runs; files-io and directories on a breenfs root | host, QEMU | QEMU |
| 6 | `enospc` | `enospc` | Host fill-and-delete | host, QEMU | QEMU |
| 7 | `crash-host` | Mac-side evidence | Clean crash and corruption corpora; seeds 1-8 | host | host |
| 8 | `checksums-scrub` | `checksum`, `scrub` | Bit flips return EIO; scrub and the checker name the block | host, QEMU | QEMU |
| 9 | `snapshots` | `snapshots` | Snapshots in the model and the crash corpus | host, QEMU | QEMU |
| 10 | `test-root` | `test-root` | Each suite on a breenfs test root | QEMU | R240 |
| 11 | `power-cut` | `power-cut` | Section 5's 12 cycles and bit-flip boots | — | R240 |
| 12 | `persistent-root` | `persistent-root` | Section 6 steps 1–6; rescue rollback and return | host, QEMU | R240 |
| 13 | `ext2-retired` | `ext2-retired` | Two verified breenfs upgrades; reclaim boot | — | R240 |

Milestones 1–2 need little R240 time and 3–9 need no R240 time; 11–12 follow the server effort's reboot, watchdog and rollback
and the users effort's accounts. The suite is named after the effort rather than `breenfs`, because its first two
categories measure the interface and the cache on ext2.

**ARM64 QEMU (D6)** runs the same categories. Power cuts on a VM are a hard stop of the VM process during a commit; that is a weaker test than removing
power from a drive with a volatile write cache, and the R240's cycles remain the power-loss evidence.
