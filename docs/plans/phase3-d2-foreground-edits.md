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
