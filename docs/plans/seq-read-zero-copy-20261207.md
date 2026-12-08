# Sequential read without the staging copy

DEV-303(4) approves reading file data straight into the caller's pages. The
#3612 profile of `disk.sequential-read` (78.9 ms on the rig, Linux 54.4 ms)
puts 171 of 295 read-syscall samples in kernel `memcpy` and 97 in user
stores. A regular-file `read(2)` copies each byte twice today:

1. `file_map::copy_cached` copies each cache page into a 64 KiB kernel buffer
   (`regular_read::zeroed`, which also clears it first), one page per map-lock
   hold;
2. `sys_read` then copies that buffer to the caller with the fault-handling
   user copy (`copy_to_user`).

The target is 64 ms (1.2x Linux). For a page whose destination is ordinary
private memory, this design removes step 2's copy, along with the buffer's
clearing and allocation. The cache-to-destination copy remains.

## Mechanism

`read(2)` on a regular file asks the filesystem for a direct read first
(`FileSystem::read_direct`, given a `ReadTarget` that describes the caller's
range). A filesystem without a page cache declines, as does a read-only
BreenFS mount, and the read runs as before.

`file_map::read_cached_into` is today's `read_cached` with the destination
generalized. Each run of `copy_cached` calls the target's hooks in a fixed
order:

- `begin`, holding only the file's I/O lock shared. The user target takes the
  caller's address-space **mapping lock shared** here. The lock order is
  filesystem locks, the mapping lock, the page-table lock, and `MapState` last
  (`address_space_core.rs`), so taking it under the I/O lock follows that order.
- `ready(at, count)`, before the page's map lock. The user target resolves the
  user pages covering those bytes to frames. It resolves up to 64 pages at a
  time under the page-table lock, stopping at the first page that does not
  qualify. A page qualifies when it lies in a private anonymous VMA with no
  installation in progress, or in the `brk` heap, and its entry is present,
  user-accessible, writable, not copy-on-write and cacheable.
- `put` (or the 00 fill for a Hole), under the map lock: a copy from the cache
  page to the qualifying frames through the kernel's direct map. This step
  takes no fault, because `ready` resolved each destination first.
- `end` before the cache can sleep (a fill, a wait on a readahead window) and
  before it returns. The user target drops the mapping lock and forgets the
  frames it resolved. The next `begin` resolves them again.

**The pin.** The pin is the mapping lock, held shared from `begin` to `end`,
not a count on each frame. These are the paths that unbind or write-protect a
private anonymous page, and each takes that lock exclusive: `munmap`,
`mprotect`, `madvise`, `brk`, fork's copy (which also write-protects the
parent) and the exec teardown. A shared-mode fault changes only an absent or
copy-on-write entry, not a writable private one. While the lock is held, each
resolved frame therefore stays the page's frame and stays writable by the
process. When `end` drops the lock, the frames are forgotten, which releases
the pin on completion, on an error and on an early return. The `UserPages`
guard drops it too. The mapping lock holder may not sleep, and the sleeps in
`read_cached` (fills and readahead waits) fall between an `end` and the next
`begin`.
(Deviation from the brief, recorded here: the brief pins frames; here the
mapping lock is the pin, because a per-frame count adds no protection while that lock
excludes the unbinding paths above.)
<!-- claim-lint:ok: kernel/src/syscall/mmap.rs and kernel/src/syscall/memory_advice.rs take change_current; kernel/src/process/manager.rs ForkCopy::copy takes change; kernel/src/memory/anon_map.rs resolves absent and copy-on-write entries. -->

**A page that does not qualify** stops the run before that file page
(`Blocked`). The bytes before it have been delivered. `regular_read::read`
then copies the next piece, at most 64 KiB, through the existing staged path.
That path's fault-handling user copy faults the page in, breaks
copy-on-write, or returns EFAULT. Afterward the read goes direct again. On its
first read, a fresh buffer therefore takes one staged piece per 64 KiB, and
direct copies after that.

## The four cases the brief names

**A fault mid-transfer.** The direct copy takes no fault, because its
destinations were resolved before the map lock. An unresolvable user page
blocks the run at that file page. The staged piece then takes the fault the
way read(2) does today. If the fault is resolved, for example on first touch or
for copy-on-write, the read continues. If not, the read returns EFAULT and
leaves the offset unchanged, as today's staged copy does. Bytes already
delivered stay delivered, as they do today after a failed copy (POSIX leaves
the buffer's contents unspecified on error).

**A concurrent munmap or mprotect of the buffer.** Either call waits for the
run that holds the mapping lock. The run's bytes land in frames that were
mapped writable for the whole run. A change made between runs is seen by the
next `begin`, which resolves the frames again. An unmapped or read-only page no
longer qualifies, so the staged piece reports EFAULT, as a read racing an
`munmap` does today. A fork is excluded in the same way. A run reads the page
tables without waiting for a fork's copy claim, because a fork takes the claim
before it asks for the mapping lock and keeps it while it waits for the run
(review of #3615); `tests/mapping_lock_copy_wait_structure.rs` holds the run
to `ProcessPageTable::leaf_under_mapping_lock`. A fork between runs
leaves the parent's pages copy-on-write, so they do not qualify until the
staged piece's write fault gives the parent its own copy. The direct copy does
not write the child's frames.

**A short read at EOF.** `read_cached_into` clips the transfer to the cache's
size, exactly as `read_cached` does. The target's bytes past the returned
count are not written: `put` and the 00 fill write exactly the bytes of the
file pages below EOF.

**A buffer that overlaps a mapping of the same file.** A `MAP_SHARED`
mapping's frames are the file's own cache pages, and a `MAP_PRIVATE` mapping's
pages are the cache's until the first write. Neither is a private anonymous
VMA, so they do not qualify, and such a buffer takes the staged path. That path
holds no I/O or map lock while it faults, so a fault that must fill that same
file's page proceeds as it does today. A direct copy's destination is
therefore not a cache page, and its source and destination do not overlap.

## Tests

- `tools/regular-read-host-tests`: the read loop with a direct step that
  blocks mid-range, followed by a staged piece. The test checks that the bytes
  are delivered once each, in order, and that a staged fault after direct
  bytes is EFAULT. It also checks the frame window's stop at the first page
  without a frame.
- `tools/breenfs-host-tests` (`read_cache.rs`) drives production
  `read_cached_into` with a target that checks the hook order. One case blocks
  at a page and checks that the refused page and the pages after it keep their
  bytes. A second case revokes a page during a fill and checks that the run
  after the fill sees the revocation. A third case stops at an unaligned EOF
  and checks that the bytes past the count keep their values.
- The VMA rule (`user_frames::direct_vma`) is checked on the shapes it decides
  between: a shared file mapping, a private file mapping, a shared anonymous
  mapping, a shared-memory object, an mmap still installing, and a private
  anonymous mapping. That rule is what sends the same-file overlap to the
  staged path.
