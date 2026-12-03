# Phase 3 D9 path-walk cost

Lane S, December 2, 2026. DEV-205(4b) follows the D7 attribution
at `9f5303813` on `fs/create-unlink-attribution-20261202`. The
implementation starts from `6596022cb`. The scope is the VFS resolver
on BreenFS format v1.

## Attribution before the fix

D7 measured 2.833 µs of exclusive pathname-walk time per create,
1.892 µs per unlink and 0.179 µs per stat. Linux's whole create in the
D7 reference takes 4.164 µs. D7 counts user pathname copying, nested
mount-lock acquisition and BreenFS edit phases separately. The walk
time does include its allocator calls. Its existing allocator trace
and the production call paths determine the counts below, so no
diagnostic boot is needed.

The rig passes absolute paths such as
`/etc/breenix/test-ssh/home/bbench/data/RUN/SAMPLE/0000/artifact-0000.o`
to each syscall. Each has nine directory components and one leaf.
The prefix stays on the root BreenFS mount, as shown in D7's
`boot1/mounts.txt`. The source paths are
[`io_work.rs`](../../userland/bbench/src/io_work.rs),
[`namei.rs`](../../kernel/src/fs/namei.rs),
[`path_bytes.rs`](../../kernel/src/fs/path_bytes.rs),
[`path_cache.rs`](../../kernel/src/fs/vfs/path_cache.rs), and
[`mount.rs`](../../kernel/src/fs/vfs/mount.rs).

| Timed operation | Component work on the normal resident prefix | Lock acquisitions in namei and its cache on that path | Path assembly in namei |
| --- | --- | --- | --- |
| Create, new leaf | Nine positive component hits and one leaf miss. The miss calls BreenFS once for the absent leaf. The backend later rechecks absence under edit exclusion. | 22 mount-table locks plus 21 cache locks. The leaf miss also takes BreenFS mount exclusion. | One name allocation and copy for each of ten components. Pending and frame vectors each allocate and grow twice. The joined parent allocates, then grows to append the leaf. |
| Unlink, native leaf | Nine positive component hits. Native unlink consumes the tenth name directly, with zero terminal cache probes. BreenFS looks up the victim under edit exclusion. | 22 mount-table locks plus 20 cache locks. Native unlink additionally takes its mutation lock and retires the victim name. | One name allocation and copy for each of ten components. Pending and frame vectors each allocate and grow twice. Native unlink skips the physical output pathname. |
| Stat, cache-only success | Ten positive component hits. Nine retain a directory pin and the terminal hit returns an attribute snapshot. Zero backend name lookups. | 22 mount-table locks plus 22 cache locks. | No copied components, allocated pending or frame vector, or joined pathname. |
| Stat, cache-only fallback | Up to nine positive steps before the failed step, followed by ten lookups in the full walk. A failed cache-only step does not increment the name miss counter. The full walk probes the terminal binding and its attributes, falling back to BreenFS if either is unavailable. | The cache-only prefix costs three mount-table locks and two cache locks for the anchor, then up to two mount-table and two cache locks per completed step. On a terminal cache miss after nine successful full-walk steps, the full walk adds 22 mount-table locks and 21 cache locks before the backend lookup, plus the terminal attribute probe if the binding was resident. | The full walk allocates and copies all ten components, then allocates and joins the physical pathname. |

The 22 mount-table locks in each full prefix are three for root
identity and the filesystem reference, ten virtual-cover probes,
and nine directory-cover probes. A warmed root anchor takes one name
and one attribute lock but does not increment the component hit
counter. Each warmed ordinary directory step takes one name and one
attribute lock, checks search permission using the parent's attributes,
and passes the child's attributes to the next step. The fast stat holds
these locks separately and validates the name revision. A name hit
does not guarantee an attribute hit. On an attribute miss, the backend
reads metadata under mount exclusion and a fill policy may acquire the
attribute-set lock again. The last unlink parent uses the existing
read-without-refill policy.

The cold positive component case adds one backend lookup-and-pin
pass, one attribute probe, a backend attribute read on a miss, and a
name-fill lock. A fill copies the name once into the binding's inline
array and can allocate a page if the set has none. The backend lookup
validates the parent directory, hashes the name and decodes its bucket.
It copies each decoded record name into an owned buffer. It does not
copy the input component to look it up, and an empty bucket has no
record to allocate or copy. Backend mount-lock retries and cache-page
allocation depend on state. These are distinct from the resolver's one
allocation and copy per input component.

In D7's phase capture, the walks disposed of 9 + 1 name buffers per
create and unlink, and 4,240 for the 10,000 stats. The latter is 424
full-walk stats, leaving 9,576 cache-only successes. The trace's
successful bucket decode frees for 100 create lookups are consistent
with first access to each of the 100 shard directories. The warm
prefix counts in the table describe one operation independent of
placement. D7's proc counter delta was 284,679 component hits and
10,684 misses across the entire sample and surrounding commands, so
it cannot assign misses between timed rows or count failed cache-only
probes. Sources are D7's `boot1/alloc-1.tsv` and
`boot1/d7-1.fs-{before,after}.txt`.

The timed walk opens 106 directories (target, release, four area
directories and 100 package directories). Their paths have nine to
twelve components. Directory entries supply their type to the user
loop. It does not resolve all 10,000 leaf names. The directory-open
walk takes the existing no-fill policy.

## Ranked fixes and prediction before code

Forecasts use the D7 matched `d2lock-after-20261202` small-files
medians: 25.688/4.164 µs create, 16.750/2.650 µs unlink and
1.625/0.530 µs stat. D6 gives the same run's walk as 1.730×
with Linux about 1.27 ms. Each candidate below is standalone.
Absolute savings are estimates. The actual comparison uses each half's
Linux run.

| Rank and mechanism | `disk.create` | `disk.unlink` | `disk.stat` | `disk.walk` |
| --- | ---: | ---: | ---: | ---: |
| Reference | 6.170× | 6.321× | 3.067× | 1.730× |
| 1. Borrow initial component bytes through the existing walk | 6.103× | 6.227× | 3.044× | 1.705× |
| 2. Reuse the terminal absence result inside the BreenFS mutation admission | 6.122× | 6.321× | 3.067× | 1.730× |
| 3. Assemble the absent target pathname in one reservation | 6.151× | 6.321× | 3.067× | 1.730× |

Rank 1 budgets 0.28 µs/create and 0.25 µs/unlink. D7 measured
0.47 and 0.40 µs of all walk allocator work, including vector growth
and backend work that this change leaves in place. It measured about
0.12 to 0.14 µs just freeing the names. The stat budget is 0.012 µs
per call, from 4.24% full walks at 0.28 µs each. For walk, 106 opens
at 0.30 µs predict 0.032 ms saved. Rank 2 budgets 0.20 µs for the
extra absence lookup. It requires authority to reuse the result under
mutation exclusion and so is a future backend design. Rank 3 budgets
0.08 µs to remove one allocation growth and prefix move on create.
The compound walk cost still contains cache and mount-table probes
that merit a separately measured design.

Implement rank 1. The input bytes outlive the walk and can back each
initial component and its physical frame. Symlink targets keep owned
components because each readlink buffer drops before the next walk
step. CWD and mount ancestry remain owned. Keep full component-length
validation before lookup, symlink depth and expanded path checks,
physical parent traversal, mount crossings, VNode pins, directory search
permissions, and the copy into the final owned pathname. The native
unlink hook only borrows its leaf name for the synchronous call.

The work-count oracle drives the real resolver on a mounted BreenFS
fixture. Resolving a ten-component pathname with an absent leaf must
make zero component copies. The expected result is the same absent
name and parent pin. The check should report ten copies on main.
DEV-39(2) test-shape adjustment. At the starting main, the integrated
VFS host target cannot compile its inherited BreenFS fixtures and
block-device shim. The dedicated host target calls the production
component splitter directly and counts components backed by storage
other than the input. It reports ten on main. A second case checks
ownership and ordering of components inserted by a symlink. The
acceptance boot covers the complete resolver and namespace edits.

The borrowed names are scoped to one call and never retained by the
cache. Unlink and rmdir still retire the name before it can cease to
name the victim. Rename retires both names. Create and link add
previously absent names, for which this positive-only cache holds no
negative entries. Create-open publishes the new positive binding
against the captured name revision and mount view. Parent and inode
attribute generations still advance at their existing edit points.
Replay builds a private view and keeps the cache on a successful
equivalent handoff. A failed replay exposing a different prefix
invalidates the view before publishing it. Recovery starts with a
fresh cache instance, and mount topology changes retain their existing
view invalidation.

Acceptance prediction. On a single ARM64 BreenFS boot, native create,
stat, directory walk and unlink complete with the expected file count
and payload size using the borrowed pathname through the actual
syscall and backend interfaces. The host oracle handles symlink and
namespace edge cases deterministically. Measure the timed rows in the
separate all-rows matched pair.

## Review of the stat and walk measurements

The ARM64 pair's stat ratio rose 4.4% and its walk ratio rose 5.3%.
Both Breenix ranges overlapped, with within-half spreads around
42% for stat and 21% for walk. DEV-187(5) calls for a deterministic
work count at that spread.

The host replay compared main `ae9f3f55f` and D9 `dae0b6e69` once
each, with fixed filesystem state and commit-worker steps. It used
the benchmark's 10,000 files and shard layout. Stat runs production
`cached_stat_from` with `resolve_attrs_from` on a miss and verifies
each inode and the 128-byte file size. Walk runs production
`resolve_directory_open_from` and `OpenFile::dirents`, with the
8 KiB record budget and checks for 106 directories and
10,000 files. The host boundary ends at VFS, before syscall record
packing and user copies.

DEV-39(2) test-shape adjustment. The replay used identical scratch
host fixture repairs on each tree because #3492 blocks the checked-in
integrated target. The repairs and counter hooks were confined to the
scratch builds.

| Work | Stat main → D9 | Walk main → D9 |
| --- | ---: | ---: |
| Full stat fallbacks / directory opens | 396 → 396 | 106 → 106 |
| Path-cache hits / misses | 103,165 / 396 → 103,165 / 396 | 1,263 / 0 → 1,263 / 0 |
| Node decodes | 276 → 276 | 21 → 21 |
| Leaf-occupancy computations | 0 → 0 | 0 → 0 |
| Decoded-node cache lookups / misses | 2,094 / 552 → 2,094 / 552 | 581 / 42 → 581 / 42 |
| Host spin-mutex acquisitions / BreenFS mount holds | 465,480 / 672 → 465,480 / 672 | 7,301 / 339 → 7,301 / 339 |
| Allocations | 12,572 → 8,612 | 23,210 → 21,947 |
| Reallocations | 1,585 → 1,585 | 1,062 → 1,062 |
| Bytes requested by allocations and reallocations | 20,248,736 → 20,224,976 | 4,845,837 → 4,838,488 |

The recorded path-cache probe and fill counts matched. The allocation
reductions match one avoided name allocation per input component
across 396 ten-component stat fallbacks and across the 106 directory
opens. The work count clears the no-regression gate under DEV-187(5).
The timing forecasts for stat and walk remain misses in the recorded
pair. The fsync timer starts on an open descriptor after the write,
so its timed path bypasses D9 (DEV-114(1)).
