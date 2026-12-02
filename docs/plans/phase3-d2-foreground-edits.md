# Phase 3 D2 BreenFS foreground edits

Lane S, December 2, 2026. This addendum follows the [phase 3 gap plan](phase3-gap-plan-20261201.md), sections 5 S2 and 6, and rulings DEV-182 and DEV-183. Format v1, publication fences and receipt semantics apply to this split.

## Attribution on current main

Run `d2attr-20261202` used the rig image and profile kernel built at the documentation-only head `3b829daf2` over `0c371a51c`. The rig took one unprofiled warm-up followed by one small-files capture at a one-minute load average of 3.65. The 543 ms window includes setup, 10,000 creates with 128-byte writes, 10,000 stats, 10,000 unlinks and cleanup. The PC sampler kept 2,926 samples and dropped 0 of 2,926. Use `profile-run.json`, `disk.create/report.json`, the raw dump and `small-files.fs-{before,after}.txt` under the profile's run ID to reproduce this table.

| Component and source | Create | Unlink | Shared window and attribution limit |
| --- | ---: | ---: | --- |
| Syscall entry-to-exit | `openat` 23.28 µs/call, `write` 4.54, `close` 0.24 | `unlinkat` 22.15 µs/call | 10,135 opens, 10,005 writes, 10,132 closes, 10,101 unlinks. Row timers were 27.75 and 22.31 µs/file. |
| Syscall CPU estimate | 17.85 µs/open, 3.59 µs/write, 0.24 µs/close | 20.41 µs/unlink | PC attribution, divided by the syscall counts. Includes scheduling code seen in that syscall. |
| VFS mutation and admission, `vfs::create_open`, `remove`, `reserve_with_pressure` | 12.01 µs/mutation, including 3.05 reservation and 8.32 edit | 17.12 µs/mutation, including 3.86 reservation and 11.92 edit | Inclusive wall spans. Create includes the directory setup's create operations. |
| Admission wait and acquisitions, `mutation_admission_lock` and `foreground_lock` | 0.60 µs and one admission per mutation (10,104/10,104) | 1.32 µs and one admission per mutation (10,000/10,000) | Admission includes materialization. The 68,568 interruptible foreground acquisitions averaged 1.68 µs before materialization, which separately averaged 0.60 µs. The capture has no per-row contended-lock count. |
| Scheduling, `schedule_from_kernel` | 1.58 CPU-µs/open | 1.80 CPU-µs/unlink | 22,286 context switches, or 1.11 per create/unlink when normalized over their combined 20,000 operations. This includes other callers and worker switches. There is no per-thread switch count in the dump. |
| B-tree `plan`, `Edit::pack`, `Edit::rebalance` | 1.48 CPU-µs/open, plus 0.29/write | 2.29 CPU-µs/unlink | Disassembly maps 12.14 CPU-ms of open, 1.48 ms of write, 20.39 ms of unlink and 33.03 ms in other contexts directly to the three inlined `Node::used` leaf-slot loops. |
| B-tree `search`, `search_in`, `reservation_nodes` | 1.35 CPU-µs/open | 1.77 CPU-µs/unlink | Additional traversals for namespace lookup, reservation and edit application. |
| `breenix_kmem_memcpy` | 1.38 CPU-µs/open, plus 0.41/write | 2.02 CPU-µs/unlink | A leaf PC identifies the copy routine. Its caller is unavailable. These samples include copies outside B-tree edits. |
| Replay and refresh, `foreground_lock` → `materialized` → `materialize` | included in admission | included in admission | 41.44 ms across 68,568 foreground acquisitions, or 2.07 µs per combined create/unlink as an upper bound. This span includes fast calls and refresh; it cannot isolate replay. Worker replay shares also enter `foreground.mount-exclusion` at freeze. |
| Commit worker, `prepare_frozen` and `commit_generation_up_to` | shared | shared | 18 publications, 220.38 ms of inclusive wall time. Drain 38.37 ms, reap/settlement 75.55 ms, prepare-files 10.71 ms, cached-write phase 80.54 ms. Kernel threads used 251.39 CPU-ms in total. Commit mount exclusion over 3,972 attempts and installs was 0.327 ms, bounding the first restart copy at 0.016 µs per combined operation in this capture. |
| Virtio block requests and waits | shared | shared | 59 reads / 2.01 ms, 1,082 writes / 38.86 ms, 32 flushes / 16.30 ms charged inside the profile. Across the slightly wider proc-counter interval, the commit device wrapper counted 36 flushes / 17.45 ms. The dump does not charge device waits to individual mutations. |

The PC estimates apportion measured busy time on each CPU over its retained samples. They and the inclusive wall spans overlap. The underlying syscall and VFS counts cover different boundaries and include setup and teardown. The create row times open, write and close. The direct create and unlink both have one ordinary-path admission. The older estimate of about 40 lock acquisitions per create predates D1 and D4.

`txn::EditStore` already stages decoded nodes, and `commit::fill` already memoizes each reachable private node's encoding and checksum during preparation. In the profiled ELF, the leaf sizing loops at `a9bd40–a9bd73` (`pack`), `a9d66c–a9d69f` (`rebalance`) and `aa2bdc–aa2c0f` (`plan`) account for 1.36 CPU-µs per create's open and write and 2.04 CPU-µs per unlink, normalized over the 10,000 files in each row. The next item is driven by that removable work.

## D2 split after DEV-183

1. **Keep encoded occupancy with each decoded leaf.** Replace full-slot scans in ordinary planning, packing and rebalance with a constant-time size check. Update the derived byte count with inserts, replacements, removals, splits, joins, clones and root-pointer patching during commit. A split still walks candidate cuts and chooses the same cut. This adapts the former plan's second slice to the measured hot sites.
2. **Reduce repeat planning, copying and replay of namespace edits.** Attribute the remaining traversals and copies after PR 1. Preserve fallible planning before the first applied edit and replay's visibility, retry and settlement contracts. Re-evaluate sharing N+1's unchanged decoded nodes using that evidence.
3. **Move the first restart copy outside mount exclusion when its share warrants it.** DEV-183(1) authorizes the existing parked-generation retry path for a refused first copy. Its check must force refusal, verify N's receipts stay pending and N+1 admits edits, and recover each crash cut. The larger foreground leaf scans take precedence in this profile.

The design detail from DEV-39(2) is to retain payload byte length in the existing decoded node, since both planning and applying edits independently check occupancy and the existing v1 packing and underfill cutoffs can use the same byte total.

## PR 1 check-first and prediction

The host checks cover a crash after node writes reach the first flush, recovery after the final flush, and byte comparison of a fixed edit sequence before and after the change. The cost oracle counts leaf entries examined solely to obtain a node's occupied size on warm create and unlink. A stable-tree edit still consults changed slots and uses the split algorithm if needed. Report the scan, acquisition and encode counts. Run the full BreenFS host crate once at the final code, build both release kernels, boot the ARM64 release rig once for small-files and fsync, then run the all-row matched pair with a fresh Linux half each time.

The sampled leaf loops account for 4.9% of create and 9.1% of unlink row time. Project roughly that reduction, allowing a small create-side update cost and rounding the unlink estimate. Fsync and hello-object estimates are smaller because the small-files capture has no isolated windows for either row. Their expected 0.6–0.7% gain is a hypothesis for the same calculation in settlement and metadata work.

| Row | Brief baseline | PR 1 predicted ratio | Whole D2 target | PR 1 share of D2 log drop | T-G pooled Linux median |
| --- | ---: | ---: | ---: | ---: | ---: |
| `disk.unlink` | 8.09× | 7.35× | 3.39× | 11.0% | 28.864350 ms |
| `disk.create` | 6.84× | 6.52× | 3.26× | 6.5% | 50.955389 ms |
| `disk.fsync` | 3.11× | 3.09× | 2.84× | 7.1% | 0.800138 ms/call |
| `compile.hello-object` | 1.49× | 1.48× | 1.37× | 8.0% | 12.077236 ms |

Apply each predicted log drop to the measured before ratio. Also report both Breenix medians divided by the pooled Linux median. T-G pools ten receipts, five each from `tg-main-20261202-a-linux` and `tg-main-20261202-b-linux`.

## PR 1 review round 2 (DEV-185)

The pre-build estimates of 4.9% for create and 9.1% for unlink count the leaf loops sampled in the two syscall paths. They total 34.01 CPU-ms. The same loops account for another 33.03 CPU-ms in other contexts in the warmed capture. Together that is 67.04 CPU-ms against 500.6 ms of combined create and unlink row wall time, or 13.4% on that denominator. The original matched pair measured the Breenix create median falling 14.0% (317.066 to 272.720 ms) and unlink falling 15.4% (223.531 to 189.025 ms). The additional sample share puts the removable work near the measured drops and supports the choice of PR 1. The shared profile window cannot assign that share to either row or turn overlapping CPU time into a per-row wall-time prediction.

The byte check pins SHA-256 digests of the complete 64 MiB durable images at generations 2 and 3, captured with the same fixture and the writer from detached main `0c371a51c`. The ordinary host run checks both digests. The encoder totals payload lengths in its existing serialization loop, so a stale count returns `InvalidNode` before checksumming or publishing the node.

The rig accepts `network` as the case ID for SCP upload. It also emits the companion download and SSH round-trip receipts because the rig runs those rows together.

## PR 1 review round 3 (DEV-187)

`small_files_stat_work_does_not_exceed_main` reuses the BreenFS small-files mount fixture. As in `userland/bbench/src/io_work.rs`, it creates all 100 hexadecimal shard directories, creates and writes 128 bytes to each `artifact-{entry:04x}.o`, then stats the same 10,000 paths in the same order. The fixture uses one in-memory mount, a fixed prefix and worker clock steps during create. It drives the production path cache's cache-only and fallback lookup calls for regular files. The host boundary omits syscall entry and mount-table traversal. A fresh host process fixes the shared cache's starting state.

The reference comes from grafting the test and its counters onto detached `origin/main` at `0c371a51c` and running `cargo test --manifest-path tools/breenfs-host-tests/Cargo.toml --lib small_files_stat_work_does_not_exceed_main -- --nocapture`. The old decoder has no payload-size accumulation to instrument. The test subtracts the counters at each stat boundary, checks each aggregate against the pinned main value and verifies every file size. Acquisitions cover the path and backend spin mutexes and BreenFS sleeping mount locks.

| Work | Main total / per stat | `1b4bfebc9` total / per stat | Fixed total / per stat |
| --- | ---: | ---: | ---: |
| Node decodes | 292 / 0.0292 | 292 / 0.0292 | 292 / 0.0292 |
| Leaf occupancy computations | 0 / 0 | 292 / 0.0292 | 0 / 0 |
| Decoded-node cache lookups | 2,332 / 0.2332 | 2,332 / 0.2332 | 2,332 / 0.2332 |
| Decoded-node cache misses | 584 / 0.0584 | 584 / 0.0584 | 584 / 0.0584 |
| Path-cache hits | 30,504 / 3.0504 | 30,504 / 3.0504 | 30,504 / 3.0504 |
| Path-cache misses | 422 / 0.0422 | 422 / 0.0422 | 422 / 0.0422 |
| Lock acquisitions | 93,872 / 9.3872 | 93,872 / 9.3872 | 93,872 / 9.3872 |

The new check is red on the original implementation because each of the 292 stat-path leaf decodes also totals its payload bytes. A trial that deferred the calculation on every decode drove the existing create fixture from 2 to 667 leaf slots examined for occupancy. The design detail under DEV-39(2) is to defer the count for no-wait read passes and their fetches because they only need keys and values, while edit-side loads and worker adoption can obtain the count within an existing decode. If an edit later needs a leaf first decoded by a reader, it computes the count on demand and caches it in the existing in-memory node using a relaxed atomic. Shared item data stays immutable. The existing create and unlink checks still measure 2 and 8 leaf slots, and both format-v1 image digests match main.

## PR 2 attribution

`d2replay-main-20261202` profiled `c87783fad` under the bench-sitting lock.
The one-minute load was 3.26 at admission and 3.15 at boot. After one warm-up,
the measured small-files run took 268.96 ms to create and write 10,000 files,
22.28 ms to stat them and 186.91 ms to unlink them. The 494 ms profile window
includes setup and cleanup. It retained 2,594 PC samples at 4 kHz and dropped
none. The two rows share one dump. The headline at `3aad75ac8` pooled ten
samples, with create at 6.280× Linux and unlink at 6.725×, fsync at 2.443× and
hello-object at 1.328×.

The create column groups `openat`, `write` and `close` (907 samples,
222.93 CPU-ms). The unlink column uses `unlinkat` (682 samples, 165.06
CPU-ms). These syscall contexts include some setup and cleanup calls. CPU-ms
uses the rig's per-CPU busy-time weights. The buckets are disjoint by sampled
symbol. Unidentified callers are kept with their sampled callee.

| Sampled work | Create samples (share), CPU-ms | Unlink samples (share), CPU-ms |
| --- | ---: | ---: |
| Edit planning, `btree::plan`, `reserve_node`, plan counts and pool reservations | 14 (1.5%), 3.46 | 15 (2.2%), 3.63 |
| Admission path estimates, mostly `btree::reservation_nodes` | 26 (2.9%), 6.38 | 25 (3.7%), 6.05 |
| B-tree search and range-walk sites | 43 (4.7%), 10.53 | 56 (8.2%), 13.55 |
| Explicit decoded-node copies, `copy_into` and clone sites | 1 (0.1%), 0.25 | 5 (0.7%), 1.21 |
| Generic kernel copy and move routines, caller unknown | 94 (10.4%), 23.04 | 86 (12.6%), 20.81 |
| Tree application, including pack, rebalance and staged node saves | 29 (3.2%), 7.16 | 29 (4.3%), 7.02 |
| Direct materialization site, including refresh | 1 (0.1%), 0.25 | 0 (0.0%), 0.00 |
| Scheduling and wake sites | 120 (13.2%), 29.64 | 53 (7.8%), 12.83 |
| Allocator sites, caller unknown | 155 (17.1%), 38.07 | 129 (18.9%), 31.22 |
| Remaining kernel work, including map lookups, inode decode, path cache and entry/exit | 424 (46.7%), 104.14 | 284 (41.6%), 68.74 |

`Files::prepare` collects fallible item and count work before applying any
item. It then plans each staged edit against the pre-edit root. Search work
also repeats outside that B-tree plan. Create checks the directory and hash
bucket in `create_node_prepared_edits`, rechecks them in
`add_entry`'s `vacant` call, and reloads them for the staged update. Unlink
looks up the victim at admission, then `unlink_edits` looks it up again,
`remove_entry` rereads the parent and bucket, and `drop_link` rereads the
victim inode. The direct `stored_inode` sites add 12 samples (1.3%,
2.95 CPU-ms) on create and 21 (3.1%, 5.08 CPU-ms) on unlink. Both paths are
used again by `Change::replay`. The search and inode-site totals contain
necessary lookups as well as repeated ones.

The PC profiler sees leaves of call stacks, so `materialized`'s direct PC
samples miss time inside its callees. Kernel threads took 870 samples
(215.88 CPU-ms), including 62 tree-search samples (7.1%), 9 planning
samples (1.0%), 9 explicit node-copy samples (1.0%), 163 generic copy/move
samples (18.7%) and one direct materialization sample (0.1%). Global copies
also serve file data, payload moves, cache and device buffers. The explicit
node-copy counts bound the work seen in those named functions only. Fitting
the three receipt intervals to the benchmark's syscall PCs places 1,632 of
1,649 phase-labelled PC samples in their expected intervals. Kernel threads took
573 of 1,506 samples (38.0%) in the estimated create interval and 230 of 913
(25.2%) in unlink. These shares include commit, device and other worker work.

The root mount's counter deltas give a separate inclusive bound on replay.
The 68,595 interruptible foreground acquisitions spent 99.25 ms acquiring
the lock and 36.20 ms in the subsequent materialization spans, including
fast calls and refresh. The enclosing mount-exclusion counter has 72,213
spans and 212.15 ms. Subtracting lock acquisition and foreground
materialization leaves 3,618 extra spans and 76.70 ms of residual time.
`commit_generation_up_to` uses that outer counter for each bounded
replay/refresh share before freeze. The other call sites are the extra sync
and split-write acquisitions and the time between the nested scopes. The
benchmark uses 128-byte writes, and the separate fsync retain-open counter
records eight spans, so split writes and sync reacquisitions cannot account
for thousands of extra spans. At eight records or inode refreshes per full
share, the extra holds represent work on the scale of tens of thousands of
steps. The 112.90 ms sum of the foreground materialization and residual
spans is a ceiling for replay across both rows and the rest of the case
(24.8% of combined create/unlink wall as a denominator). It includes refresh
and accounting overhead, and some of the time overlaps benchmark execution.
The capture has no replay-only per-row wall measurement.

Other shared work includes 18 publications (201.25 ms inclusive),
35.88 ms of dirty drain, 53.95 ms of reap and settlement, 10.27 ms of
file-tree preparation and 87.61 ms in cached writes. The two short
publication-exclusion scopes total 0.30 ms over 3,678 attempts and installs.
That also bounds the first restart copy's exclusion time in this run. The
device trace reports 53 reads / 1.71 ms, 1,121 writes / 44.08 ms and 32
flushes / 18.95 ms. It does not charge the waits to individual rows. The
whole capture saw 22,001 context switches.

### DEV-193 remaining work

Matching both spellings of Rust trait symbols moves the previously
unmatched small-object allocator symbols into the allocator bucket. The
corrected shares are 155 samples (17.1%, 38.07 CPU-ms) on create and 129
(18.9%, 31.22 CPU-ms) on unlink. The remaining kernel bucket has 424
samples (46.7%, 104.14 CPU-ms) and 284 (41.6%, 68.74 CPU-ms). The table
ranks individual symbols by sample count. Repeated `OrderedMap` methods
have distinct instantiations in the ELF. The kernel-thread column spans
the entire shared window.

| Rank | Create syscall contexts | Samples | Unlink syscall context | Samples | Kernel threads | Samples |
| ---: | --- | ---: | --- | ---: | --- | ---: |
| 1 | `OrderedMap::range` | 30 | `OrderedMap::get_mut` | 25 | `OrderedMap::get` | 77 |
| 2 | `park::context_inputs` | 25 | `Files::stored_inode` | 21 | `crc32c::update_hardware` | 35 |
| 3 | `slice::binary_search_by` | 18 | `need_resched` | 20 | `btree::decode_verified_node` | 26 |
| 4 | `OrderedMap::get_mut` | 18 | `OrderedMap::range` | 20 | `Files::stored_inode` | 20 |
| 5 | `handle_irq` | 15 | `slice::binary_search_by` | 15 | `OrderedMap::get_mut` | 16 |
| 6 | `need_resched` | 14 | `OrderedMap::get` | 12 | `btree::visit_range_ordered::walk` | 11 |
| 7 | `sys_open_from` | 13 | `namei::walk_with_unlink` | 10 | `BufferCache::submit_admitted` | 11 |
| 8 | `preempt_enable` | 13 | `path_cache::lookup_open_with` | 9 | `park::context_inputs` | 10 |
| 9 | `timer_interrupt::rearm_timer` | 13 | `OrderedMap::find` | 9 | `virtio::block_mmio::transfer` | 10 |
| 10 | `Files::stored_inode` | 12 | `memcmp` | 9 | `OrderedMap::find` | 9 |
| 11 | `ParkHooks::sleep` | 11 | `breenix_uaccess_load` | 8 | `OrderedMap::remove` | 9 |
| 12 | `breenix_kmem_memset_zva` | 11 | `preempt_enable` | 8 | `breenix_kmem_memset_zva` | 8 |
| 13 | `OrderedMap::get` | 10 | `btree::check_bounds` | 8 | `btree::check_bounds` | 8 |
| 14 | `breenix_uaccess_load` | 9 | `park::context_inputs` | 7 | `slice::binary_search_by` | 7 |
| 15 | `memcmp` | 8 | `MountState::retain_open` | 6 | `txn::View::read_node` | 6 |
| 16 | `KernelHooks::end_wait` | 8 | `OrderedMap::find` | 6 | `OrderedMap::try_insert` | 6 |
| 17 | `btree::check_bounds` | 7 | `OrderedMap::get_mut` | 6 | `memcmp` | 5 |
| 18 | `OrderedMap::get_mut` | 7 | `txn::View::read_node` | 5 | `Arc::drop_slow` | 5 |
| 19 | `preempt_disable` | 7 | `copy_path_bytes_from_user` | 5 | `EditStore::take_decoded` | 5 |
| 20 | `OrderedMap::try_insert` | 7 | `NamePage::remove` | 4 | `OrderedMap::try_get_or_insert_with` | 5 |

The allocator's small-object take accounts for 46 create and 17 unlink
samples, and large-span allocation accounts for 29 and 36. Code identifies several callers. `Files::prepare` stages keys
and encoded values. `btree::plan` reserves copies, vector capacity
and empty shells. Commit replay calls the same namespace editors.
During a freeze, `VfsFiles` copies names for the replay record.
`BreenFs::new_node` allocates the vnode, cache state and touch pin,
and the new fd allocates its description. The write allocates page-cache
frames and metadata staging. Namei allocates copied components and walk
stacks on both paths. Native terminal unlink allocates no new vnode or
data page. Map removals and edit-pool drops can free storage, and a
final orphan cache release can free pages. The leaf PCs cannot
distinguish these callers' shares.

### Acquisitions and wakes

The small-files create phase includes `openat(O_CREAT|O_TRUNC)`, a
128-byte write and close for each file. With positive bindings and attrs
warm, it takes one read-only pass for the absent name (the lookup also
detects an existing file or a symlink), one `create_open` mutation
acquisition, and one small-write admission acquisition. The absent case
installs the prepared descriptor without a second open or a truncation.
Dropping the last vnode takes no mount lock. Plain unlink uses
`namei::unlink_from` and the BreenFS terminal callback. One mutation
acquisition does the victim lookup, sticky and write/search permission
checks, admission and edit. Orphan cache drops are outside this
acquisition. Parent or ancestor binding misses can each require a
lookup pass and a separate attr pass. Device misses and pressure
retries can add acquisitions.

The parent directory attr often costs an extra pass per file even when
its binding is warm. `MountState::edited` invalidates that snapshot at
every create or unlink and then reads the updated inode when the
directory vnode is pinned. The next walk needs current attrs.
Publishing the complete updated directory attrs in the resident record
can avoid the new acquisition while preserving namei and the locked
permission checks. On a collision or absent record, the read-only
pass is still needed. The capture's 68,595 acquisitions are per mount
across create, unlink, stat, setup and workers that use the foreground
entry. The 10,104 create, 10,006 write and 10,000 unlink wait spans
identify the mutation entry for each operation.

After a write, the last `NodePin::drop` queues its close notification
and wakes the commit worker if the retained cache is dirty. The worker
can then acquire the mount to drain notifications and again to check
publication. Write admission requests a pass at the dirty threshold,
and successful namespace edits wake when publication is requested.
Plain unlink of a closed file has no last-close wake of its own. It can
park behind a current holder. Unlock checks announced waiters and
publishes wakeups. Device completions and generation progress also
wake sleepers. `schedule_from_kernel` accounts for 75 create and 46
unlink samples, and `EventQueue::pay_owed_wakes` for 27 and 3. The
profiler's 22,001 switches cover the system during the shared case,
about 1.10 per create or unlink together or 0.73 with stat included.
Neither denominator assigns switches to a wake producer.

The dedicated holder profile, `d2lock-holder-20261202`, started under
the bench-sitting lock with load 3.49/4.42. It had counters for the
initially-free observation, foreground and commit holders, bounded
materialization, and the acquire/release gaps between the lock and its
observer. QEMU PID 91723 stopped producing serial output while mounting
the root and did not answer SSH within 240 seconds. The last marker was
the BreenFS CRC-32C implementation selection, before mount completion.
The authorized boot yielded no lock counts. The original timer includes
both fast and contended acquisitions, so the split and holder fractions
remain unknown.

### Ranked fixes after DEV-193

The ratios are standalone estimates against the DEV-191 headline.
They use the capture's 1.447 µs inclusive mount acquisition mean as a
budget, with a discount for overlap, fast acquisitions and cache
replacement work. Fsync and hello-object keep their headline ratios.
The benchmark fsync interval starts after the namespace operation.
Hello-object makes only a few namespace edits per compile.

| Rank and mechanism | `disk.create` | `disk.unlink` | `disk.fsync` | `compile.hello-object` |
| --- | ---: | ---: | ---: | ---: |
| 1. Update resident parent attrs with the inode BreenFS already reads after the edit | 6.09× | 6.44× | 2.443× | 1.328× |
| 2. Reuse the validated directory, bucket and victim inputs within a planned namespace operation | 6.15× | 6.46× | 2.443× | 1.328× |
| 3. Use sorted object fences in COW grant estimates and reuse the first path estimate | 6.17× | 6.56× | 2.443× | 1.328× |
| 4. Reduce repeat allocations of spare nodes and shells in the fallible edit pool | 6.23× | 6.65× | 2.443× | 1.328× |

Rank 1 removes at most one parent-attribute acquisition per file in
each row, about 14.5 ms each if those holds cost the mount-wide mean.
Budget 8 ms effective wall time per row after allowing for other
holders, cache misses and the cost of replacing the cache record.
BreenFS already has `PathCache::replace_attrs` and uses it under the
same lock on writes. Reuse it for complete, current directory
snapshots, with the existing invalidation fallback for pending touches,
refresh or no resident record. The cache update is best effort and
needs no allocation. Namespace permission rechecks, fallible planning,
replay, retry and per-generation settlement stay in their existing
paths. Format v1's encodings are untouched.

Rank 2 retains the 5.4/7.5 ms estimate derived from repeated search and
inode-read sites. Rank 3 budgets about 4.5 ms per row from reservation
walks. Rank 4 budgets about 2 ms per row from directly sampled planning
work. The leaf PCs give no allocator caller shares for a larger
prediction. The first restart-copy bound remains 0.30 ms across the
sample. DEV-193 excludes subtree carry-forward across freeze and
install, which would require scratch reconciliation and a revised
phase boundary.
