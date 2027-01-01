# D10 · BreenFS recovery space contract

## #3576: a second schedule below R0, and releases that keep R0

A one-ROOT cut below R0 mounted writable only when one placement rule, best
fit, led to a certified schedule of steps that never lower FREE. Two cuts in
the tree have enough PENDING to restore R0, and no such schedule: the best
fit places a SPACE copy at the start of the one FREE run that a later
release has to join (`fragmented-seed` at 60 units against an R0 of 61, and
`node-goal-restart` at 6 against 7). The mount failed with EIO.

**Second policy.** `recovery_service::certify` runs with one of two
policies, and the certificate names it for the replay:

| Policy | Node placement | Releases of one promotion | A cleanup step below R0 |
| --- | --- | --- | --- |
| `BestFit`, always first | the smallest FREE range that fits | the first 16 by address | may not lower FREE |
| `KeepJoins`, only when `BestFit` certifies nothing | the smallest FREE range with a place that costs one unit now, and one unit once every PENDING run is FREE | at most 16, whole chains of adjoining runs, those that add the most units first | may lower FREE when what is left covers the step's own peak, since its releases return later in the schedule |

Each policy is a function of the durable cut alone. So the remainder of a
certified schedule is certified from each of its cuts, by the same policy,
or by `BestFit` before it; a cut that main recovers takes the steps that it
took before. The reuse rule is as before: a promotion takes only runs
released two generations ago, so no step writes over a block that the last
two durable roots or a snapshot reach. `recovery_space.rs` cuts the power
after each superblock, before each flush, and among the node writes, with
the writes in order and with the last one alone, and mounts each cut again.

With `KeepJoins` the volume recovers when its PENDING, its deleted files,
and its FREE can restore R0. When they cannot (`dead-edge` at 3 units, a
volume with no FREE unit), the mount is read-only and nothing is written:
`Recovered::unwritable` is `Space`, and the log says what the owner can do.
Before, that mount failed.

**Releases keep R0 when they free something.** A cut between R0 and R mounts
writable (DEV-259), but every release had to keep R, so nothing could be
deleted there. `trial_release` now asks for R only from a release whose
blocks all wait for a later step (the unlink of an open file, or a deleted
ROOT that leaves DEAD nodes), which the service step funded by the rest of R
frees. Any other release keeps R0. A closed file whose whole deletion does
not fit is settled a second time as an orphan of the cleanup service, with
the service's first step in the same post-image: the 1,800-extent file of
`linked-300` (R0 = 139, R = 971) goes in batches of 16, and each publication
on the way keeps R0. The names "stops at R" in the sections below are older
than this rule.

## DEV-259: the writable mount and the service floor are one predicate

#3542 merged as 5d64203e6 with an open review Critical
(https://github.com/ryanbreen/breenix/pull/3542#issuecomment-7423167396).
After DEV-257 the cleanup service installed cuts down to R0, but the
writable mount accepted a one-ROOT cut only at U >= R, or below R when
the evaluator certified a non-decreasing climb back to R. The writer's
service admission (`settled_service`, `reserve_service`) does not test
that climb.

The Critical holds. From the code: `reserve_service` and
`settled_service` admit at R0; `Census::holds_floor` and
`single_root_price` priced R; below R an orphan step is a `Rebuild` step
that may not lower FREE, and a promotion must raise it. The check shows
it on the first cut: on the dense orphan at U = R = 2,105 the worker's
first step installs a cut of 2,090 units, which fails the writable
mount with EIO.

**Choice: option (a).** Below R, a one-ROOT cut mounts writable when its
FREE stock holds R0 at its own tree heights. Reason: the code has no
unfunded allocator below R. Ordinary allocation and root creation stop
at H (`available_single_root`); releases and overwrite renames stop at R
(`release_single_root`, and `trial_release`'s post-image must cover R);
atime touches are dropped below H; the cleanup service keeps R0; and a
one-ROOT writable mount reclaims itself only the orphans a release priced.
That last clause was false at 093259a4c and is true from 582222889; see
"#3571 review Critical" below.

### #3571 review Critical: a file unlinked while open

The review found the allocator option (a) assumed away. A file unlinked
while open is admitted as a release that prices only its unlink, since its
deletion waits for the last close, and `set_inode_open` takes no grant when
it closes. `reclaim_orphans` then deleted the whole file (`delete_inode`) in
the commit after the close, on a one-ROOT mount too, outside the cleanup
service and below R or R0.

It holds. Check, committed at 563da7850 before the fix:
`tools/vfs-host-tests/tests/snapshot_ioctl.rs`
`file_unlinked_while_open_near_r_is_reclaimed_above_r0`
opens the 1,800-extent file of the new `linked-N` fixture at U = R + 30
(R = 971, R0 = 139, heights (2, 1)), unlinks it and closes it. The sync
after the close must succeed, and each durable cut must hold R0 and mount
writable until the file is gone. Red at 093259a4c: the sync fails with
ENOSPC at `OrphanCut { units: 1001, r: 971, r0: 139, extents: 1800,
inode: true }`. Green from 582222889. In the host run at f5c74557d the
sync succeeded and the worker reclaimed the file in 112 more passes. Each
durable cut held R0 at its own tree heights (139 units at the start, 61 at
the end, after the trees shrank) and remounted writable. The lowest cut held
943 units and the last 3,279.

Fix, 582222889: the in-core orphan index gains a `service` flag, meaning no
release priced the orphan's deletion. It is set for orphans found at mount,
as `unvalidated` was, and for an orphan whose file was open when its last
link went. On a one-ROOT mount `reclaim_orphans` skips these, and the
cleanup service reclaims them one bounded step per publication under its R0
grant (`next_recovered_orphan`, `reclaims_orphans`). Volumes with more than
one ROOT are unchanged.

An orphan closed at its unlink keeps main's reclaim in the next commit.
Near R its release settles privately, and `trial_release`'s post-image
includes that reclaim and must cover R. Far above R the estimate is granted
and main's path runs (DEV-250(2b)); this PR does not change that path. An
uncommitted probe on the same fixture unlinked the closed file at seven
stocks from R + 60 to R + 2,000: it was refused (ENOSPC) up to R + 1,400,
and at R + 2,000 it was reclaimed with each durable cut holding R0 and
mounting writable.

Cost: the service takes one step per publication, so a one-ROOT volume now
reclaims N files unlinked while open in at least N back-to-back
publications after their close, where main reclaimed them in one commit.
Several service steps in one publication, each under its own R0 grant, would
remove that cost. That changes DEV-251(1)'s one-step-per-publication rule,
so it is left for a coordinator ruling and not done here.

**DEV-261(3) rule (replaces the cost above):** on a one-ROOT volume the
first unfunded publication after the close prices the deletion of the
orphans unlinked while open on a private copy of the preparation
(`deferred_orphans_fit`, settled because the per-orphan estimate does not
grow with a file's extents), and only a deletion whose settled price
would take U below R, or whose blocks the release gate refuses, goes to
the bounded service, while the rest are reclaimed in that one
commit as on main before #3571 (`snapshot_ioctl.rs`
`files_unlinked_while_open_on_a_volume_with_room_go_in_one_commit`).

#3572 review answers (DEV-39(2) details, each in `snapshot_ioctl.rs`):

- **Per orphan, not per batch.** Pricing takes the longest prefix of
  the closed orphans, fewest EXTENT and XATTR items first, whose settled
  deletion fits: the whole batch first, then a binary search, one copy per
  halving. Reason: one expensive orphan sent its whole batch to the
  service, and each set taken is settled whole, so R is checked on the set
  itself (`one_expensive_orphan_leaves_the_small_ones_to_one_commit`).
- **Ordered by items, not data blocks** (second round). The key is the
  EXTENT and XATTR items the inode holds, the measure the service's
  batches count. Reason: data blocks leave XATTR items out, so a file of
  600 XATTR items and no data block sorted first and sat in each prefix
  tried (`an_xattr_heavy_orphan_leaves_the_small_ones_to_one_commit`).
- **A trial that runs out of memory does not fit.** Those orphans go to the
  service, whose steps take no trial. Reason: returning the ENOMEM parked
  the generation and retried the same trial, so a sync could wait forever
  (`a_pricing_trial_the_heap_cannot_hold_does_not_stall_the_sync`, run
  once for plain ENOMEM and once for a transaction map's refused node).
- **Pricing cannot fail a sync** (third round, DEV-265(2a); replaces the
  second round's `heap_refused` filter). The floor is checked first: at
  or below R no orphan item is read and no copy is made. Pricing is
  infallible: any failure of the listing or of a trial, whatever the
  error (ENOMEM in any form, a read error, an admission timeout on a cold
  leaf), ends the search, the orphans outside the longest prefix whose
  trial fitted go to the service, and the generation goes on. Reason: a read error in the listing,
  which ran before the floor check, abandoned the frozen generation and
  latched the mount read-only (`a_pricing_failure_never_fails_the_sync`).
  The search stops at the first failed trial rather than trying a shorter
  prefix, so a cold device cannot add more trials to the sync that asked.
- **A second ROOT waits for the cleanup.** On a one-ROOT volume, snapshot
  creation publishes again while a closed orphan is still owned by the
  service or not yet priced. Reason: the snapshot kept the closed file, and
  the two-ROOT volume then reclaimed it whole with no grant, which at
  R + 600 failed the publication and the mount
  (`snapshot_waits_for_the_cleanup_of_a_file_unlinked_while_open`).
- **The wait covers only what was owed at the request** (third round,
  DEV-265(2b); replaces the second round's shrinking-cleanup rule). After
  its first sync, which applies the closes made before the request, the
  request lists the closed orphans owed (`owed_orphans`, in inode order,
  from in-core flags with no item read) and waits while one of them is
  still owed (`owes_orphan`, one map lookup). A cursor walks the list from the
  first that may still be owed. The service also takes orphans lowest
  inode first, so the whole wait makes about one lookup per listed orphan
  plus one per publication. The request returns ENOSPC when a
  publication leaves the live tree and the free stock unchanged, and has
  no EAGAIN return. Reason: the second round recounted the remaining
  orphan's items under the mount lock at each publication, and a trim
  batch on a live file left the count flat, so a quiet mount saw EAGAIN
  (`snapshot_waits_only_for_the_orphans_owed_at_its_request`,
  `snapshot_on_a_quiet_mount_waits_through_trims`). DEV-39(2) detail: the
  ruling suggested a sequence number or a count. A list of inode numbers
  is exact without a new field in the in-core orphan or in the copied
  view state, because inode numbers come from a per-tree counter
  (`next_inode`) and are not reused. An orphan closed after the request
  can still be in the snapshot; DEV-266(1) rules where the cutoff sits
  Minor, and the fourth round below governs how the two-ROOT volume then
  reclaims it.
- **Cleanup cannot fail a commit at any number of ROOTs** (fourth round,
  DEV-266(2)). `reclaim_orphans` skips an orphan flagged `service` or
  `deferred` whatever the number of ROOTs, not only on one ROOT. On a volume holding
  more ROOTs, `deferred_orphans_fit` prices the closed ones of either kind
  (`awaits_pricing`) with the same settled trial, against main's exact
  release gate and with no R check, since such a volume has no R. The
  set that fits is deleted under its grant. The rest are not attempted:
  they stay recorded and owed, holding their space, and the next unfunded
  publication prices them again; back on one ROOT, the one-ROOT rules take
  them. Reason: the two-ROOT publication deleted such an orphan whole with
  no grant, so a deletion that ran out of space abandoned the generation
  (`an_orphan_that_does_not_fit_a_low_space_two_root_volume_stays_recorded`).
  Cost: while an orphan does not fit, each unfunded publication on that
  volume lists the waiting orphans' items and runs up to one trial per
  halving, as the one-ROOT search does once.

DEV-39(2) details:

- **A flag, not a second index.** `service` is a third bool beside `work`
  and `unvalidated` in the one orphan map (DEV-88(1)), so a close still
  flips flags without allocating. Reason: the service already owns orphans
  found at mount; widening which orphans it owns changes no interface, lock
  order or on-disk item.
- **One fixture kind.** `recovery_space.py` gains `linked-N`, the
  `orphan-N` file still linked as `next`, so the check reuses the
  1,800-extent geometry the review's example names.
- **The two-ROOT check fails the trial instead of running out of space**
  (fourth round). DEV-266(2)'s check asks for a low-space mount where a
  large orphan's deletion does not fit. The check fills the model volume
  to where writes are refused, then makes the deletion not fit by failing
  its pricing trial with ENOSPC, which DEV-265(2a) makes "does not fit".
  Reason: on a volume holding more ROOTs a release may spend the global
  reserve that writes may not. In the probes for this check the old code
  deleted the orphan with room to spare, even with the global reserve cut
  from 4,096 to 64 blocks: a 2,000-extent orphan shared with the snapshot
  cost 52 blocks of 300 free, and 4,000 rewritten extents cost 176 of 500
  (free blocks before and after the fsync). Neither probe came near a
  deletion that overruns main's gate after a fill.
- **Mount recovery deletes an orphan whole only when that fits** (fifth
  round, DEV-268(1); replaces the fourth round's "mount recovery still
  reclaims whole", whose phase-boundary change DEV-268 approved). On a
  volume holding more than one ROOT, `fsync_reclaiming` still clears
  `service` and `deferred`, then prepares the ROOT's orphan deletion on
  recovery's private files view before committing it
  (`Committer::commit_prepared_files`, split out of
  `commit_files_trimming` with its steps unchanged). A space refusal
  (ENOSPC) in that preparation writes no block: the orphans stay recorded,
  and the mount is exposed, writable only at U >= R0 as before. The mounted
  writer's view finds them flagged `service`, so its priced publications
  take them when they fit (fourth round above) and the bounded service
  takes them once one ROOT is left. Reason: `commit_files_trimming` turned
  that refusal into EIO, which failed the mount, reachable after a clean
  shutdown once the fourth round leaves such an orphan recorded
  (`a_two_root_remount_leaves_an_orphan_that_does_not_fit_recorded`).
  DEV-39(2) details:
  - Per ROOT, not per orphan. Recovery tries the ROOT's whole set in one
    commit, as main does, and on a refusal leaves the whole set to the
    mounted writer, whose pricing takes the longest prefix that fits.
    Reason: a per-orphan search at mount would add trials to the boot
    path, and that pricing already exists in the mounted writer.
  - Only ENOSPC means "does not fit". A preparation failure of another
    kind (a read error, a refused heap request) still fails the mount with
    EIO, as before. Reason: DEV-268(1) covers a deletion that does not
    fit, and those failures are not about space.
  - The check finds no room in FREE through a test-only hook in
    `txn::reserve_extent` (`btree::measurement::refuse_allocations`), set
    only around the remount. Reason: as for the fourth round's check, a
    release may spend the global reserve, so no host fill reaches a
    deletion that overruns the space. A variant that drives a real
    refusal through the snapshot's ROOT-create reservation (the review's
    Minor) was not added, for the same reason: no cheap fill reaches it.
- **The commit worker's stack** (DEV-269, after the boot gate failed at
  30fde13dc). The smoke boot's commit worker (tid 3, `breenfs-commit`)
  wrote its 4 KiB guard page just after init started; the saved x30 is in
  `SpaceState::try_clone`. Cause, from the production ARM64 kernel's
  disassembly: on origin/main (46cd12aa7) `prepare_frozen` is out of line
  (21,376 bytes), and at 30fde13dc LLVM inlined it into
  `commit_generation_attempt`, whose frame grew from 39,904 to 51,008
  bytes. That frame sits under `freeze`'s direct-call chain to
  `try_clone` (79,200 bytes of frames), so the publication budget of
  `tests/arm64_breenfs_boot_stack_test.py` read 135,136 of 131,072
  bytes. #3569's guard covers this chain, but this branch had not run it.
  Fix: `prepare_frozen` keeps the attribute that holds it out of line,
  with its code unchanged; the stack stays 128 KiB. The guard then reads
  124,064 of 131,072 bytes (7,008 bytes of margin; origin/main, 7,040).
  DEV-39(2) detail: the guard also walks to
  `Files::prepare_commit_trimming`, where this PR's pricing trial and
  recovery's prepare-then-commit end at neither earlier leaf, with a 20 KiB
  reserve for the chain below it, and a leaf name now ends the walk at each
  of its generic instances. Reason: the ruling asked for the call edges
  this PR added to be covered; at the fix they read 99,184 of 131,072
  (publication) and 54,864 of 65,536 (boot stack), green at 30fde13dc as
  well.

| Where | Before (5d64203e6) | Now |
| --- | --- | --- |
| O(1) writable mount (`Census::holds_service_floor`) | U >= R | U >= R0 |
| Evaluator price and replay handoff (`single_root_price`) | R | R0 |
| Full checker RS1 (`single_root_price`) | R | R0 |
| Cleanup service (`reserve_service`, `settled_service`) | R0 | R0 (unchanged) |
| Releases, overwrite rename | R | R (unchanged) |
| Ordinary allocation, root creation, `f_bavail` | H | H (unchanged) |

Below R0 the mount still evaluates within the 2 s cap and refuses a cut
it cannot certify, now against R0.

Checks, committed at c369e0039 before the fix and red at 5d64203e6 (one
run, 32.0 s):

- `snapshot_ioctl.rs` `each_cut_of_a_dense_orphan_at_r_mounts_writable`:
  `fragmented-8g-726-u2105` (FS and SPACE at level 2, R = 2,105,
  R0 = 265). The orphan's 726 one-block extents fill two FS leaves, and
  each data block sits between two one-block FREE runs. The worker runs to
  completion. After each pass the test checks that at most one generation
  was installed, that the durable cut holds R0, and that it remounts
  writable. Red: "pass 1: OrphanCut { units: 2090, r: 2105, r0: 265,
  extents: 710, inode: true } does not mount writable: Errno(5)".
  Green from 04989c4b3. In the host run at 5da8716ee the worker reclaimed
  the orphan in 46 passes. 5 of the 46 cuts were below R; the lowest held
  2,079 units against R0 = 265, and the last 2,428. Each of the 46
  durable cuts remounted writable.
- `snapshot_ioctl.rs` `cleanup_service_keeps_r0_one_unit_above_it`: pins
  R0 at 7, 100, 139 and 265 units for heights (0, 0), (1, 1), (2, 1) and
  (2, 2), then runs four worker passes on the 1,800-extent orphan at
  U = R0 + 1 = 140. Each cut must hold R0 and remount writable, so a
  service that ignored R0 would fail it. Red: "OrphanCut { units: 140,
  r: 971, r0: 139, extents: 1800, inode: true } does not mount writable:
  Errno(5)".

DEV-39(2) details:

- **The evaluator's price is R0 too.** DEV-259(3a) names the O(1) mount
  rule. `single_root_price` also moved to R0. Reason: with R there, a cut
  below R0 whose certified schedule reaches R0 but not R would be refused,
  although the R0 cut it climbs to mounts writable, and RS1 would flag
  cuts the writer itself installs.
- **A capped-evaluation fixture moved.** `recovery_bounds.rs`
  `below_r_evaluation_stops_at_its_cap` used `orphan-512` as its below-R
  cut. 512 units is above R0 = 139 at heights (2, 1), so it now mounts
  writable. The capped case uses `orphan-100` and is renamed
  `below_r0_evaluation_stops_at_its_cap`. `orphan-512` joins the
  no-evaluation check, renamed `writable_mount_at_r0_evaluates_no_schedule`.
- **The crash remount runs on a plain disk.** The dense check remounts
  each durable cut through `read_conformance::Disk`, not a second
  `RecordingDevice`, so a pass holds one extra copy of the 8 GiB image
  rather than three. The worker itself still runs on the recorder.
- **726 orphan extents.** Two full FS leaves are enough to be dense, and
  they keep the check to about ten minutes on the Mac, because each pass
  copies the 8 GiB image.

## DEV-257: the cleanup service's floor R0

DEV-257 settles the orphan at exactly U = R with option (a) and a named
floor. A one-ROOT volume now has three thresholds, each with one owner,
defined together in `reserve.rs`:

| Threshold | Owner | Stops at | Code |
| --- | --- | --- | --- |
| H = max(G/4, R) | ordinary allocation, root creation, `f_bavail` | H | `Ledger::single_root_hold` |
| R, first COW edit plus one bounded cleanup step | releases (unlink, rmdir, truncate, remove-xattr, overwrite rename, last-snapshot delete) | R | `single_root_floor` |
| R0, recovery's first COW edit | the cleanup service (trim, orphan and reap steps), under the per-step rule | R0 | `single_root_service_floor` |

R0 <= R <= H: R0 prices fewer paths and items than R's step, and H is
max(G/4, R). The writer's service grants
(`FrozenGeneration::reserve_service`, for trims, orphan steps and reaps)
and the settled service step (`settled_service`) now use R0 where they
used R. Release admission is unchanged. At DEV-257 the writable-mount
rule was also unchanged (writable at U >= R, and below R only with a
certified non-decreasing schedule that reaches R); DEV-259 above moves
it to R0.

| Heights (FS, SPACE) | R units | R0 units | R0 blocks |
| --- | ---: | ---: | ---: |
| (0, 0) | 7 | 7 | 28 |
| (0, 1) | 157 | 61 | 244 |
| (1, 1) | 690 | 100 | 400 |
| (2, 1) | 971 | 139 | 556 |
| (1, 2) | 1,332 | 190 | 760 |
| (2, 2) | 2,105 | 265 | 1,060 |

At one-leaf geometry (0, 0) R0 equals R, because the 20-path step and the
one-path edit copy the same single nodes.

Check first: `snapshot_ioctl.rs`
`mounted_worker_reclaims_the_orphan_at_r_without_crossing_r0`, committed
at 0604d5a69. The test mounts the line-889 fixture (1,800-extent orphan,
U = R = 971) and runs the mounted worker until inode 16 is gone. After
each pass it checks two things:

- the installed cut holds at least its own R0;
- that durable cut, which is what a crash between steps leaves, mounts
  writable.

Eight identical cuts in a row fail the test as a stalled service. On the
old admission it fails at pass 8 at 971 units with 1,800 of 1,800 extents left.
With R0 the worker reclaims the orphan in 113 passes. The first four cuts
are below R (946, 921, 941 and 961 units; the lowest is 921, against
R0 = 139), and each of them mounts writable through the evaluator.
The stock then climbs as PENDING is promoted, to 3,279 units at the last
cut, whose heights are (0, 1).

DEV-39(2) details at this head:

- **R0's arithmetic.** R0 is R's counter arithmetic for one FS leaf path
  that releases no item (`edit_floor(h_fs, h_space, 1, 0)`; R is
  `edit_floor(h_fs, h_space, 20, 16)`). Reason: the ruling defines R0 as
  recovery's first COW edit, and pricing that edit with the same bound
  R uses for the step keeps R0 <= R without a second model of a COW edit.
- **One floor field.** `SingleRoot::floor` carries the floor that binds
  the admission: R for ordinary and release admission, R0 for a service
  grant. No new `Operation` variant was added. Reason: a service grant
  already goes through the release limit (`release_single_root`) with
  main's release exemption; only the floor differs.
- **The fence.** An unchanged publication still fences when the service
  cannot take its step. That now happens at R0 rather than at R.
- **The replaced worker check.** The worker check at R (`4fc6cab5a`)
  asserted that each cut kept R and that the orphan stayed at U = R. That
  was the behaviour DEV-257 rejects. The new check uses the same fixture
  and keeps the writable remount. It drops the old R + 100 case, because
  a start at U = R now takes a step on its first pass.

## Review answer at 8cec8b771 (#3542, one Critical, four Majors)

Each finding has its check committed first, red on the code before its
fix.

| Finding | Check (red before the fix) | Fix |
| --- | --- | --- |
| Critical: `/proc/breenix/waits` readable without authorization | `tests/procfs_waits_authorization_test.py`: no `require(Operation::Trace)` before `render_waits` | The `Waits` arm requires `Operation::Trace` before it renders or logs. |
| Major: the mounted worker at R | `snapshot_ioctl.rs` `mounted_worker_keeps_r_and_services_the_orphan_above_it`: at U = R the first worker pass installed 967 units, below R = 971 | A publication whose only work is a mount-time orphan the service cannot take now fences. A service step the estimate refuses is settled privately (`settled_service`). |
| Major: partial orphan cut fails F7; the last step removes the remaining xattrs at once | `recovery_space.rs` `bounded_orphan_service_cuts_check_and_bound_xattr_removal`: F7 on the first service cut | The orphan step records no TRIM item and removes at most 16 extent or xattr items. |
| Major: overwrite rename held at H | `snapshot_ioctl.rs` `single_root_overwrite_rename_draws_below_the_hold`: ENOSPC at U = 800, R = 690, H = 1,024 | `Operation::Rename` keeps main's block gate and the release floor R, with the settled trial. |
| Major: last-snapshot delete writes back unrelated mappings | `snapshot_ioctl.rs` `last_snapshot_delete_does_not_write_back_unrelated_mappings`: ENOSPC from a dirty mapping | The retry calls `publish_open_generation`, which does not run `sync_mappings`. |

What the worker check found beyond the review. On the 1,800-extent orphan
fixture (R = 971, H = 1,024), the worker before this fix:

- took no service step at U = R + 1,500;
- took a step at R + 2,500;
- at U = R, spent 9 units over its first three idle publications;
- left a 962-unit image that failed its writable remount.

The idle spend is the fence condition. It required no orphans at all,
so each publication rewrote an unchanged ROOT. The missing steps come from
`trim_batch_estimate`, which prices the orphan's paths at more units than
R. The settled step at R + 2,500 spent 25 units.

DEV-39(2) details at this head:

- **The orphan step's shape.** A step that finds at most `TRIM_BATCH`
  EXTENT and XATTR items left removes them, the inode, any TRIM item and
  the ORPHAN record together, as main's reclaim does. A larger orphan loses
  at most `TRIM_BATCH` extent items per step, then at most `TRIM_BATCH`
  XATTR buckets per step, and records no TRIM item. Reason: the partial
  cuts keep F7, and the last step's 16 items plus INLINE, TRIM, INODE and
  ORPHAN are the 20 paths R prices; the recovery evaluator (`edit_inode`)
  takes one more step for the inode, which a production step need not
  copy. A first version deferred the inode to its own step, and two
  existing host checks caught it (ops.rs
  `namespace_replacement_and_orphan_recovery`, and the vfs model stream
  seed 2, which remounted with a half-cleaned orphan).
- **`Operation::Rename`.** A rename that replaces a name asks for a new
  `Operation` variant in `reserve.rs`. Its limit is min(main's ordinary
  block gate, the release floor R). Reason: DEV-250(2b) makes overwrite
  rename a release, and the production-change table keeps main's
  `Allocate` block gate for it.
- **Settled service admission.** When the estimate is refused on one ROOT
  and U > R, the worker runs the step on `admission_copy` of the
  preparation. It admits the step if the post-image covers R. The grant is
  the blocks the copy allocated, through main's release gate. Reason:
  DEV-227(1a) prices steps from the settled successor. The copy clones the
  space state once per publication, and only while the estimate refuses.
- **The fence.** An unchanged publication fences below H, as before. It
  now also fences when its only orphans are owed to the bounded service
  (`Files::reclaims_orphans`). Reason: DEV-222(2) requires each installed
  cut to keep R.
- **The delete retry.** The last-snapshot retry calls
  `publish_open_generation`, which is `sync()` without `sync_mappings`.
  Reason: main's delete only published the generation.
- **Fixtures.** `orphan-N-xK` adds K XATTR buckets to the orphan, with
  SipHash-2-4 written in the fixture and checked against its existing
  DIR_ENTRY offset. `rename-edge-N` adds 6,000 FREE blocks in three-block
  runs to `unlink-edge-N`.

### The orphan at exactly R (settled by DEV-257, option (a); see above)

At U = R no service step can keep R: an orphan step spends COW units and
releases its extents to PENDING, not FREE. DEV-222(2) and DEV-227(1b)
forbid installing a cut below R, so the step defers. The worker check
asserts that the cut stays at R and remounts writable. The orphan stays
until something else raises the stock above R plus the step's settled
cost, which was 25 units on the fixture. Main reclaimed the orphan at
mount. Closing this needs one of these changes to the contract:

- let the orphan step spend below R;
- mount at U >= R + one settled step;
- accept ENOSPC as the answer at R (DEV-227(2)).

## DEV-251 checkpoint

DEV-251 changes how a one-ROOT volume mounts and how R is priced. The
rest of DEV-250 stands: two thresholds, main's admission and `f_bavail`
with U far above H, releases down to R, the service under R, and
wait-and-retry across a publication.

- **Mount at U >= R (DEV-251(1)).** Selection already walks the chosen
  cut's SPACE tree to count ROOTs. The same walk now sums FREE blocks and
  units and reads the live ROOT's FS level. When the FREE blocks match the
  superblock and the stock covers R, a writable mount evaluates no
  schedule and runs no orphan reclaim (`recover.rs`, `Census::holds_floor`).
- **Bounded service.** Each orphan found at mount is the writer's service
  work: one step per publication, in the slot a pending trim uses, and
  admitted by `reserve_service` against R, as trims are (DEV-227). A step
  validates the orphan as `reclaim_orphans` does and removes at most 16
  extents (`TRIM_BATCH`), then at most 16 xattr buckets per step. The
  inode and ORPHAN record go in the step that finds at most 16 extent and
  xattr items left, with those items (`ops.rs`,
  `recovered_orphan_step`; since January 2027 a step takes up to 1000
  items where the ledger grants them, `SERVICE_BATCHES`; corrected after the #3542 review above, which
  found the earlier TRIM-to-0 step broke F7). Volumes with more than one ROOT keep
  main's reclaim at mount.
- **Below R.** The evaluator certifies a non-decreasing schedule as before,
  but hands off at the first cut that holds R, leaving remaining work to
  the service. Before each trial it polls a cap, `EVALUATION_CAP_NS` =
  2 s on the kernel's monotonic clock. A cap reached first returns
  `Deadline`, which a writer sees as EIO at the `recovery-space` stage
  before any write. Read-only recovery is unchanged.
- **R from the step bound (DEV-251(2)).** `single_root_floor(h_fs,
  h_space)` is a constant of the two tree heights. The size of the SPACE
  tree no longer enters it. See the formula under *Floor, hold and
  availability*.

| Heights (FS, SPACE) | R units | R blocks |
| --- | ---: | ---: |
| (0, 0) | 7 | 28 |
| (0, 1) | 157 | 628 |
| (1, 1) | 690 | 2,760 |
| (2, 1) | 971 | 3,884 |
| (1, 2) | 1,332 | 5,328 |
| (2, 2) | 2,105 | 8,420 |

| Volume | Heights | G (blocks) | R | H = max(G/4, R) |
| --- | --- | ---: | ---: | ---: |
| 64 MiB suite scratch, as formatted | (0, 0) | 4,096 | 7 | 1,024 |
| 64 MiB with a level-1 FS and SPACE | (1, 1) | 4,096 | 690 | 1,024 |
| 8 GiB rig seed | (1, 1) | 10,485 | 690 | 2,621 |
| 8 GiB at level 2 | (2, 2) | 10,485 | 2,105 | 2,621 |

G is mkfs's `clamp(total/200, 4096, 262144)`. In these four rows R stays
below G/4, so H, ordinary admission and `f_bavail` stay as DEV-250
recorded them. DEV-251(2) asks for an R larger than the plan's F_U to be
stated: the 8 GiB rig seed's R is 690 units against the old F_U of 200.
The 64 MiB scratch falls from 23 to 7, and the fragmented fixture from
8,845 to 2,105.

DEV-251(1) timing, host release probe (`examples/recovery_probe.rs`). The
fragmented 8 GiB fixture has a 100,000-extent orphan, FS and SPACE at
level 2, and a fixture G of 4,096. Its R is 2,105 units, so H = 2,105.

| Tail COW units | Path | Result |
| --- | --- | --- |
| 9,000 (U >= R) | writable `recover(true)` | 58.0 ms and 56.3 ms (two runs) |
| 9,000 (U >= R) | `recover(true)` plus the first writable files view | 341.8 ms and 371.4 ms |
| 2,000 (U < R) | writable `recover_within` with the 2 s cap | EIO in 303 ms after 14 cap polls; the evaluator refused (RecoverySpace) before the cap |
| 2,000 (U < R) | read-only recovery | selects the cut |

The orphan is still on disk after the U >= R mount. On the 1,800-extent
fixture the writer reclaims it at no more than 16 extents per publication,
113 or 114 publications (`recovery_space.rs`). The forced-cap
path is the deterministic check `recovery_bounds.rs`.

DEV-39(2) details recorded at this head:

- R counts distinct node copies, not change paths. A level of height `k`
  below the root holds at most `441^k` nodes, and one transaction copies a
  node once, so each level is capped at that width. Reason: the per-path
  count gave R = 198 at one-leaf geometry, which refused the 64 MiB
  cleanup that the tree's own size makes trivial.
- The census declines the O(1) path when a FREE or ROOT record does not
  decode or the summed FREE blocks differ from the superblock. The
  evaluator then decides. Reason: the evaluator already classifies such
  cuts (RS2), and the census must not admit what it could not read.
- A FREE run shorter than four blocks adds blocks but no COW unit, as in
  the FREE index.
- Tests of the old behaviour are restated, not weakened:
  - Whole-schedule evaluation at mount and the orphan reclaimed at mount
    became "mounts at R, the service reclaims in bounded steps".
  - The 64 MiB fixtures moved from R = 23 to R = 7: `unlink-edge-11`
    (R + 4), `unlink-edge-7` (at R), and `promote-edge-4`, which keeps the
    eligible PENDING range below R.
  - The snapshot delete is checked on either side of its successor's
    R(1,1) = 690: refused at 4 and 690 units, exact at 700 and 1,024.
  - m7 counts the space that admits a shrink above R.
  - The fragmented drain fixture keeps 450 alternate eight-block holes, so
    its cut holds R and the full check's RS1 stays clean.
- `recovery_step::single_root_service_reaps_between_floor_and_hold`
  keeps its fixture of 200 units, which lies between R = 7 and H = 1,024.

DEV-251 checks, committed first at `021e307c3` and run against the
previous production code (`check-red.log` and `check-red-behaviour.log`
in `~/Library/Caches/fastr-rollout/2026-12-04/d10pr3/`):

| Check | Before DEV-251 | Head |
| --- | --- | --- |
| `recovery_bounds.rs`: R by heights; forced cap gives `Deadline` and writable EIO with no write; a cut at R mounts with no cap poll | red: does not compile (no `recover_within`, `evaluate_within`, `Deadline` or two-height floor) | pass |
| 1,800-extent orphan mounts at R; the writer reclaims it at 16 or fewer extents per publication | red | 113 or 114 publications |
| Wide SPACE orphan mounts at R; one service step reclaims it | red | pass |
| Below-R promotion defers to a pinned reader; its crash cuts recertify | red (low-8 at the old R) | pass |
| Namespace recovery leaves its orphan to the first publication | red: reclaimed at mount | pass |
| 64 MiB release and recovery boundaries at R = 7 (five `recovery_step` cases) | red: old R = 23 | pass |
| m7 shrink above R; fragmented drain holding R | green restatements | pass |

The DEV-250(3) timing stop below measured the previous evaluator, which
simulated the whole schedule from a cut above R. This head no longer runs
that path at U >= R.

## DEV-250 checkpoint

DEV-250 supersedes DEV-245/246 where they conflict. On a one-ROOT volume
admission uses two thresholds. `R` is recovery's first COW edit plus one
bounded cleanup step, the `F_U` price below. `H = max(G/4, R)`.

- Ordinary allocation, CreateRoot and `f_bavail` use main's block formula
  with one units guard, `U - grant units >= H`. Metadata grants carry no
  per-block unit charge.
- Releases and the cleanup service may spend down to R. Below R a release
  returns ENOSPC with its name, links and contents unchanged.
- A release or service step that a publication delays waits for it and
  retries through main's pressure path.
- A cut is writable when `U >= R`. Below R, writers get recovery-space EIO
  unless a certified non-decreasing schedule reaches R.
- This head removes the low-stock mode, the `4(K-F_U)/3` margin and the
  per-operation release arithmetic.

DEV-39(2) details recorded at this head:

- The release path tries main's estimate grant first. When R refuses it
  and the open generation retains no grants, a settled private trial admits
  the release if the post-image FREE stock covers R at its own geometry.
  With retained grants, the refusal goes to the pressure path, which
  publishes them first. Reason: a trial that ran with retained grants left
  their metadata debt unfunded, and the 900-row grant oracle caught it.
- Recovery steps start at 4,096 extents and halve to 1 against the
  remaining budget. The step stays stateless, so a restart certifies the
  same handoff. Reason: the 16-item slice needed more than 100 receipts
  for an 1,800-extent orphan.
- The wide-orphan and 2,560-unit fixtures sit below R at whole-tree SPACE
  pricing. Their tests assert RecoverySpace with the production price and
  check the work and restart bounds with no route price. Reason: DEV-250(2e)
  refuses those cuts.
- The evaluator samples the kernel heap at each meter charge and prints
  `heap_peak_bytes` and `meter_peak_bytes` on the serial console
  (DEV-250(4)). Host builds report 0.

### DEV-250(3) timing stop

The host release probe used an 8 GiB fixture with about 1.01 million FREE
runs and a crash-left orphan of 100,000 extents. The evaluator is
read-only. Writable recovery ran on an APFS clone of the fixture.

| Tail COW units (R) | Evaluation | Receipts / attempts | Writable recovery | Writable open, total |
| --- | ---: | ---: | ---: | ---: |
| 8,192 (R = 8,859) | 0.306 s, RecoverySpace | 0 | not run (below R) | not run |
| 9,000 (R = 8,845) | 29.58 s | 1,107 / 12,035 | 37.83 s | 38.16 s |
| 12,000 (R = 8,793) | 0.478 s | 26 / 26 | 1.62 s | 1.93 s |

Just above R, each step's halving search runs up to 13 whole-tree trial
edits before one fits, which takes the worst case past 2 s. Logs are under
`~/Library/Caches/fastr-rollout/2026-12-03/d10pr3/d10single/two-thresholds/`.
The earlier 4.505 s evaluation and 107.201 s writable open were measured on
the pre-DEV-250 code at `b235e0623`.

## DEV-240 scope

**D10-1R** applies when the volume has exactly one durable ROOT, the live
root. Price the first recovery COW edit and one bounded ORPHAN or TRIM
cleanup step at the volume's geometry, and use that floor for the recovery
hold and `f_bavail`. The merged slice-2 service evaluates and replays the
cleanup. A legacy cut with `U = 0` receives RS1 from the full checker
and writable EIO before any disk write. The selected generation remains
available read-only. A positive cut can mount writable below the floor. The D8 `RECOVERY_SPACE_CONTRACT` precondition
is satisfied only on a volume using this single-root contract. D8's other
activation preconditions still apply, and the compile-time constant stays
false until D8 activation also gates deferral per volume.

Creating the first snapshot or clone drains deferred state and uses main's
exact admission. A volume with an additional ROOT also uses main's exact
path, including in the 64 MiB acceptance cases. DEV-241 makes deleting
the last additional ROOT the one exception. The DEV-236 to
DEV-239 bounds and counterexamples below are the starting point for
**D10-M**, the separate design for bounded SPACE settlement, closure during
ordinary writes, and restart.

### Floor, hold and availability

The floor is counter arithmetic on the two tree heights. No tree is read
(`reserve::single_root_floor`). One cleanup step edits a bounded batch of
16 extent or xattr items of one inode, or finalizes its INODE, INLINE and
TRIM items and the ORPHAN record: 20 FS leaf paths. Under DEV-251(2) the
SPACE tree's node count no longer enters R. With `W = 441`, the internal
fanout, and `copies(h, p) = 1 + sum over k = 1..h of min(p, W^k)`:

```text
N_fs    = copies(h_fs, 40) + h_fs + 2        (20 paths and a merge neighbour each,
                                              one split per level, a new root)
C_space = 6*(N_fs + 1) + 3*16 + 3             (allocation and release records,
                                              item heads, the ROOT update)
N_space = 2*copies(h_space, C_space) + 1      (each copy may split, a new root)
R   = F_U = N_fs + N_space + 1                (and the first edit's node)
R0  = the same with 1 path and 0 items        (recovery's first COW edit, DEV-257)
F_B = 4*R
H   = max(floor(G/4), R)
A   = min(A_main, max(0, 4*(U - H) - s))             (ordinary, f_bavail)
A_r = min(b - charged - F_B, max(0, 4*(U - R) - s))   (releases)
A_s = min(b - charged - 4*R0, max(0, 4*(U - R0) - s)) (cleanup service)
```

DEV-257 replaced the service's R with R0 in `A_s` and in the settled
service step; see "DEV-257: the cleanup service's floor R0" at the top.

Here `U` is the live FREE units and `s` the ledger's unspent grant blocks.
With U far above H, `A = A_main` and admission and commit cadence equal
main's.

| Volume | Geometry | `R` | `H` | `f_bavail` (main) |
| --- | --- | ---: | ---: | ---: |
| 8 GiB rig seed | FS level 1; SPACE level 1, 79 nodes; `G = 10,485`; U = 486,026 | 690 | 2,621 | 1,933,620 (1,933,621) |
| 64 MiB suite scratch | FS level 0, one SPACE leaf, one FREE run of 16,352 blocks; `G = 4,096` | 7 | 1,024 | 12,256 (12,256) |

Figures use the FREE and tree census in
`~/Library/Caches/fastr-rollout/2026-12-03/d10/bench-geometry.txt` and the
formula above. They are arithmetic, not mounted measurements. DEV-250
priced R at 200 and 23 on these rows. H is unchanged, so `f_bavail` is too.

Checkpoints of a cut below H skip optional access-time edits. Below H an
unedited fence keeps the ROOT record and can mature PENDING without
allocating a replacement for an identical record.

### Writable recovery and RS1

DEV-259 replaced R with R0 in this rule and in the evaluator's price; see
the DEV-259 section at the top. The text below is the DEV-251 rule.

`recover_detailed` counts ROOT items in the selected cut. With exactly one
and FREE stock that holds R, it mounts writable without evaluation, and
its orphans go to the writer's bounded service (DEV-251(1)). With exactly
one below R, it runs the slice-2 evaluator, priced at R and capped at
2 s, before any device write, including slot repair. A space refusal returns EIO at the
`recovery-space` stage. Other evaluation failures report
`recovery-evaluate` (RS2 in the full checker), separate from RS1. Evaluation
and restart work limits scale with the partition's block count. Selection
verifies each SPACE node once, checking parent bounds and the FS ROOT
pointers on the same walk. Otherwise slot repair runs, and the certificate replays
through the same publication, publishing each cut to concurrent readers
and stopping at a reader's pin. A cut with more than one ROOT keeps main's
orphan loop. `breenfs-check --full` adds
`error RS1 recovery-space generation G: B=… U=…` and exits 4 when the
evaluator refuses a single-ROOT cut. That pass runs the writer's
evaluator on purpose. The format checks stay independent.

### Last snapshot deletion and the single-root floor

One 64 MiB v1 image has two ROOTs sharing the live FS tree, 4,096 FREE
blocks in runs holding just four COW units, and no PENDING, DEAD, ORPHAN
or TRIM. On main `6607658ae`, the production `SNAPSHOT_DELETE` ioctl
returns success and installs generation 3 with one ROOT and FREE stock
`(4,080 blocks, 0 COW units)`. Both images pass the independent full checker with
exit 0. A cold writable reopen on main succeeds without a write. Slice 2
returns `RecoverySpace` for the successor with a floor of only one
four-block node.

DEV-241 approves the transition rule. Deleting the last additional ROOT
is admitted from the settled single-root post-image: the private
deletion must leave `F` in blocks and units at the post-delete
geometry. Otherwise `SNAPSHOT_DELETE` returns ENOSPC before visibility
with the ROOT and its references intact. A funded deletion runs main's exact
path unchanged. The durable PENDING bootstrap alternative is not
authorized and belongs to D10-M if that design needs it.

### Checks

Each check was committed before the production change and run against
main `6607658ae` with only the check applied. Logs are in
`~/Library/Caches/fastr-rollout/2026-12-03/d10pr3/d10single/`.

| Check | Main | Head |
| --- | --- | --- |
| Pinned unlink with `f_bavail = 0` (64 MiB, line 762 shape) | red: unlink succeeds (`unlink-red.log`) | ENOSPC, name and link kept |
| 1,800-extent orphan, writable recovery from (4,096, 1,024) | red: EIO (`large-red.log`, `legacy-red-main.log`) | completes, full check warnings only |
| Last snapshot delete at 4 and 512 units (DEV-241(3)) | red at 4 units: `Ok(0)` (`snapshot-exit-red-main.log`) | ENOSPC at 4, exact success at 512 |
| Single-ROOT zero-unit orphan, `--full` RS1 | red: exit 1, no RS1 (`legacy-red-main.log`) | exit 4 with RS1 |
| Same cut, writable recovery | green control: EIO, no write | EIO before any write |
| 64 MiB snapshot and clone keep main's exact admission | green control (`snapshot-exact-main.log`) | unchanged |
| Fragmented hold (8,192 blocks, 1,024 units) | red at e7f95fa51 (ledger line 818) | `f_bavail = 0`, create and write ENOSPC |
| ARM64 boot stack, single-root recovery path (`tests/arm64_breenfs_boot_stack_test.py`) | red at 72c1339f7: 107,168 of 65,536 bytes; main has no `evaluate` symbol | 56,400 of 65,536 bytes |
| Single-root orphan on a sparse SPACE tree with 2,838 nodes | `6ca70725e`: evaluator returns `Limit` before any write | Certifies cleanup and the same handoff on cold restart from both published cuts |
| ARM64 production point-edit lookup (`tests/arm64_breenfs_point_lookup_test.py`) | Integer-log trap branches in the unmetered `search_in` specializations | Metering has no trap branch; metered stores retain the same charge for valid nodes |

DEV-250 checks, committed first at `a7756ca32` and run against the
production code at `f3b6e1ff6` (`run2-check-red.log` in the
`two-thresholds` notes):

| Check (`recovery_step.rs`, `recovery_space.rs`) | Before DEV-250 | Head |
| --- | --- | --- |
| One-ROOT `f_bavail` is main's less at most H | red: far below main's | min(main, 4(U - H) - s) |
| Allowance at U = H + 480 and at U = H | red: 1,377 blocks | 1,504 blocks; 0 at U = H |
| Closed small-file unlink at U = R + 4 | green control | succeeds |
| Pinned unlink at U = R | red: admitted | ENOSPC, name, links and contents kept |
| Below R with no restoring schedule | red: writable | EIO before any write |
| Recovery restores R before handoff (14 units, R = 23) | red: handoff below R | handoff at or above R |
| Release during a publication | green control | waits and succeeds |
| Service step between R and H | green control | reaps |
| 1,800-extent orphan receipts | red: more than 4 | at most 8 |

In the earlier table, the Head column of the pinned-unlink and
fragmented-hold rows records the DEV-245/246 head. At this head the pinned
unlink at R refuses as shown in the DEV-250 table, and the fragmented hold
(U = H = 1,024) still gives `f_bavail = 0`.

The wide-tree host check measured 78.5 ms in evaluation and 2.78 s in
recording-device replay, excluding the cold-restart assertions.

DEV-246 host release timings:

| 8 GiB image | Production evaluator | Writable mount in host adapter |
| --- | ---: | ---: |
| ARM64 rig seed | 2.83 ms | 8.85 ms |
| Fragmented with 8,192 COW units, 1,050,518 FREE blocks and one orphan | 248 ms | 1.30 s |

The fragmented certificate made two cleanup receipts, counted 2,130,925
item actions and 9,513 node fetches, and charged 524,465,872 peak bytes.
The byte meter accounts for scratch and retained allocations, including
conservative charges for FREE ranges. The evaluator measurement excludes
slot selection and uses the host release build without the host test
assertions. Mounted timings include selection, evaluation and replay.

The follow-up host release probe combined the fragmented 8 GiB geometry
with a 100,000-extent orphan. The cut started with 1,050,518 FREE blocks
and 8,192 COW units. Evaluation took 112.75 s and issued 12,261 receipts
with 6,242,117 node fetches. This exceeds DEV-246(2)'s 2 s threshold before
writable replay or VFS setup. A separate 1,024-extent cut evaluated in
451 ms and completed writable recovery in 1.41 s.

### Production changes against main (D10-1R)

| Entry point | Main | D10-1R (DEV-250) |
| --- | --- | --- |
| Create, write, CreateRoot and `f_bavail` on one ROOT | `b - G - charged` | min(main, 4(U - H) - s); no per-block unit charge on metadata grants |
| Unlink, rmdir, truncate-shrink and remove-xattr on one ROOT | admitted against `b - charged` | main's estimate against R; when R refuses and no grants are retained, a settled private trial admits it if the post-image covers R; otherwise main's pressure path publishes and retries; below R, ENOSPC with the name, links and contents kept |
| Commit-time TRIM and DEAD reap | block-only release grant | admitted against R; below H an unedited fence keeps the ROOT record |
| Orphans found at a single-ROOT writable mount | reclaimed whole at mount | one bounded service step per publication, 16 extents, or up to 1000 where R allows, admitted against R in the trim slot (DEV-251(1)) |
| `SNAPSHOT_DELETE` of the last additional ROOT | exact | ENOSPC before visibility when the single-root floor would not survive (DEV-241) |
| Writable mount or recovery of a single-ROOT cut | main's orphan loop | at U >= R, writable from the selection walk's FREE count with no evaluation; below R, writable only after a certified non-decreasing schedule reaches R within 2 s (steps of 4,096 extents halving to 1), otherwise EIO at `recovery-space` before any write |
| `breenfs-check --full` on such a cut | no recovery-space finding | RS1 for recovery-space and RS2 for other evaluator failures, exit 4 |
| Recovery evaluator | no bounded recovery evaluator | carries one FREE index between steps, journals edited ranges, and prints its kernel heap and meter peaks |
| `statfs` after filling the 64 MiB scratch to ENOSPC (guest case `enospc/bavail-excludes-reserve`) | `f_bavail = f_bfree - 4096` | the case bounds `f_bavail <= f_bfree - 4096` (DEV-243(1)); not re-measured at this head |
| Volumes with more than one ROOT | exact | unchanged |

### Design details (DEV-39(2))

- The restart bound uses the cut's exact PENDING item count for the second PENDING scan because the other typed item ranges are disjoint.
- The wide-tree orphan check uses live REF keys to create the wide topology because fragmented FREE can independently exhaust the trial workspace before the restart bound is evaluated.
- Point lookups meter only stores that opt in at compile time, because the production stat and edit specializations must omit the extra work and integer-log branch.
- The mount keeps the installed generation's FREE units next to its
  superblock, updated at each install, because the D8 scratch fork has no
  FREE index to read.
- A release that needs a settled trial waits and revalidates through ordinary publication admission when the view has a log or uncaptured dirty data, because neither view can price a settled post-image.
- A single-root refusal records the operation's own limit (`A`, or the
  release limit) as the ledger observation's last field, where main records
  `A_main`.
- Existing host checks that asserted main's one-ROOT `f_bavail = b - G - s`
  now compare with the block, hold and split-run bounds, where `U` and
  `F_U` are read from the image's own FREE index. The D8
  pressure-attribution oracle compares a refusal with that limit. The
  publication backstop asks one block past the release limit, which now
  leaves `F`. The orphan-recovery check expects the evaluator's certified
  handoff generation instead of main's single cleanup commit.
- Root creation keeps its own `Operation::CreateRoot`. Under DEV-250(4)
  it takes the H guard like ordinary allocation.
- The writable refusal for the zero-unit cut is a green control on main,
  which already returns EIO there without a write. The legacy checks moved
  from the two-ROOT "low" TRIM fixture to a single-ROOT orphan fixture,
  since DEV-240 keeps two-ROOT cuts on main's path.
- The three DEV-236 to DEV-238 multi-root checks left the branch as D10-M
  oracles. Copies are in the rollout cache under `d10single/d10m-oracles/`.
- The ARM64 root mount runs on the 64 KiB boot stack. With the evaluator
  under `recover_detailed` below `mount_with`'s 30,176-byte frame, the
  after half of the first matched pair stalled in the root mount after the
  BreenFS CRC-32C boot line. `mount_with` now recovers first and builds
  the mount in an out-of-line `mount_recovered`. The evaluator's candidate
  producers write through one caller slot (frame 20,928 to 7,600 bytes).
  Main's orphan reclamation moved verbatim into an out-of-line
  `reclaim_orphans`. The boot stack check covers the evaluator's deepest
  direct-call chain to `FrozenCommit::prepare`, plus a 16 KiB reserve
  for the generic calls below it.
- The guest case `enospc/bavail-excludes-reserve` bounds the full-volume
  value (`f_bavail <= f_bfree - 4096`) instead of main's equality, and
  `enospc_profile::bavail_reports_ungranted_headroom_after_write_refusal`
  asserts the exact allowance from the image's FREE index (DEV-243(1)).

### Open review decisions for D10-1R

DEV-250 settles the DEV-245(1) and DEV-246 decisions recorded here earlier.
Issue #3544 tracks the open findings. DEV-251(1) replaced the
DEV-250(3) timing stop: at U >= R the mount runs no evaluation, and below
R the evaluation is capped at 2 s.

## Original contract and multi-root design record

DEV-225(4) approves the D10 design under DEV-223(2). The contract uses
BreenFS v1 layout, keys and reference counts. DEV-220 introduced one
recovery service, DEV-222 gave recovery precedence at the space boundary,
and DEV-223 moved the recovery gate from D8 PR 4a to D10. D8's deferred
namespace activation remains a separate decision.
[D8 plan](phase3-d8-deferred-edits.md#v1-durability-and-recovery-cuts)

DEV-226(3) settles the boundary between the fixed snapshot-deletion
witness and the per-step DEAD certificate. DEV-227 protects that route
by checking the installed stock of each settled successor against its
own repriced floor. DEV-229 permits certified below-floor rebuilding
and requires each deletion route to leave the remaining routes funded.
DEV-230(1) adds one maximum cleanup step's debit above that floor
and requires linear pricing in the number of named roots.
[Per-step stock invariant](#per-step-stock-invariant)

DEV-236 replaces the exact route pricing and work-based root limit described
below. DEV-237 approves the slice 3 stock calculation in
[Maximum-geometry stock](#dev-236-maximum-geometry-stock).
DEV-238 defines when deletion completes and the removed root's hold returns.
[Deletion completion](#dev-238-deletion-completion)

**Answers to ledger line 764**

1. **Bound both kinds of cleanup and publish progress.** Use one service for
   writable ORPHAN and TRIM records. Each maintenance transaction edits at
   most 16 extent or xattr items from one inode, or finalizes one record.
   Certify SPACE settlement and the successor before writing. The live
   worker may combine certified work with a user checkpoint.
2. **Price retained copies and reprice on sharing.** Fund cleanup from the
   candidate's real FREE runs, including copies that another ROOT or a DEAD
   node keeps live. Snapshot and clone creation must fund the change in
   cleanup demand and fund each durable named root's route to removal
   and reclaimed space, with at most one route running at a time.
3. **Preserve the hold across releases.** Charge a stock-consuming release
   and its complete cleanup sequence to ordinary headroom. A release may
   temporarily spend held stock only with a certified continuation that
   restores it. Preserve the successor's recursive deletion floor
   throughout ordinary service and admission. Below the floor, a
   rebuilding step preserves or increases installed stock and preserves
   or lowers the floor. The protected deletion route can spend stock
   below the floor using its certified suffix.

The pre-write evaluator governs writable v1 recovery and the full checker.
The exhausted line-762 and #3511 cuts fail with a recovery-space finding.
Explicit read-only mounts still expose the selected image.
[Legacy images](#legacy-images)

## What main does and what the probes established

- `recover_detailed` repairs the selected superblock's companion before writing.
  It visits each writable ROOT, including detached writable roots, and calls
  `fsync_reclaiming` once for each that contains an ORPHAN. `Files::reclaim_orphans`
  walks the unpinned orphans and `delete_inode` walks the inode's entire key range
  before SPACE settlement. Recovery leaves TRIM to the mounted writer.
  `reclaim_orphans` also runs in ordinary publication. A grant for one unlink
  or one TRIM says little about the accumulated work in that transaction.
  [Recovery](../../kernel/src/fs/breenfs/recover.rs)
  [Files](../../kernel/src/fs/breenfs/ops.rs)
- A 16 KiB COW node takes four **contiguous** 4 KiB blocks. `reserve_extent`
  first tries FREE and can promote PENDING. SPACE work then applies promotion,
  ROOT updates, delayed REF heads and PENDING, including the work caused by
  writing SPACE itself. `PROMOTE_BATCH = 64` limits a scan buffer, while
  `Promotion::apply` can drain the eligible runs without a per-transaction cap. The
  live reaper can process 16 DEAD nodes per commit. A service step needs its
  own limits on both. [Allocation and settlement](../../kernel/src/fs/breenfs/txn.rs)
  [FREE and quarantine](../../kernel/src/fs/breenfs/space.rs)
- `snapshot_edits` increases the incoming refcount of the shared root.
  Descendant ownership changes lazily when `Transaction::prepare` copies a
  shared node and increments outgoing references. The child path may become
  shared during that same descent. A child's initial refcount of one alone
  cannot make its old address a future FREE credit.
  [Snapshot creation](../../kernel/src/fs/breenfs/ops.rs)
  [COW](../../kernel/src/fs/breenfs/txn.rs)

The Nov 27 audit groups R13's quarantine memory and linear scans under
T3 and T6, and its local BreenFS finding L5 records the 16-node reaper cap.
The unbounded ORPHAN walk above comes from the current recovery code.

The probes used main `57faeef55`. The probe results describe those saved images. Current grant and settlement
references below point to main after D8 PR 4 (#3512).
The artifacts are historical host evidence in
`~/Library/Caches/fastr-rollout/2026-12-03/d8pr4a/` and `../d8pr4/`.

| Cut | Existing evidence |
| --- | --- |
| Line 760 and #3511 | 4,096 FREE blocks in runs of length at most three, `U=0`, one ORPHAN, no PENDING or DEAD funding. Full checker exit 0. First cleanup COW returns ENOSPC and writable recovery maps it to EIO. See `fragmented-reserve-{check,recovery}.log`. |
| Line 762 | With both inodes pinned, exact unlink gets a 348-block estimate and spends seven units (28 blocks). FREE moves from (4,096 blocks, 7 units) to (4,068, 0). Both cuts pass the full checker. Writable recovery succeeds from the preimage and fails EIO from the post-image. At 128 initial units it leaves 121 and the following two-orphan preparation spends seven. See `exact-reserve-main.log`, `exact-reserve-positive.log` and `exact-reserve-prepare-cost.log`. |
| Large orphan, line 764 | One inode with 1,800 one-block extents and no PENDING or DEAD. The 1,024-unit image has 17 SPACE nodes at level 1. The checker reports only occupancy warnings. Main exhausts 1,024 units. With 2,304 units it uses 1,826 units or 7,304 blocks **before the first publication**. See `large-orphan-proof.log` and `large-orphan-check-*.log`. |
| Shared orphan, line 764 | A read-only snapshot keeps the original paths of an empty pinned orphan. Recovery changes live FS REF units from five to eight, with 12,204 data blocks in both images. Both full checks exit 0. The three extra live units (48 KiB) cannot return via PENDING while so referenced. See the reproduced before/after counts in `shared-orphan-proof.log`. |
| D8, line 765 and #3512 | Shared funding protects a charged grant against competing allocation. V1 records carry no grant identity. D8's singleton namespace certificate cannot fund a victim's recovery, and final-close wake is only a trigger. The activation dependency needs a separate cleanup grant and hold. |

## Cleanup transactions

Index work by durable ROOT ID and local inode number. Use the ORPHAN and TRIM
key ranges in each writable ROOT, including default, active, staged and
detached roots. Read-only roots contribute references and feature bits without producing
service work.
An ORPHAN takes precedence over a TRIM of the same inode. VFS pins suppress
live orphan cleanup until the last descriptor and mapping pin is gone.
Size/extent work on a linked inode stays serialized with write, truncate and
grow. In mount recovery the dead process's inode pins are gone. Device
generation pins still control physical reuse.

| Step | Edits to the FS tree | Durable progress |
| --- | --- | --- |
| ORPHAN slice | Remove up to 16 EXTENT or XATTR buckets at their existing keys, retaining the INODE and ORPHAN. Decrement `nblocks` by the logical block count removed. Retain size and file kind. | Remaining keys in the inode's range identify the next slice. Holes in the unlinked regular file satisfy F7. Its empty ORPHAN and zero-link INODE still satisfy F5. |
| ORPHAN final | After the extent and xattr ranges are empty, remove INODE, optional symlink INLINE, ORPHAN and optional TRIM together. | Neither a dangling marker nor a partially removed symlink can be selected at restart. A symlink retains INLINE until this step. |
| TRIM slice/final | Take up to 16 overlapping EXTENT items. Keep the head of a crossing extent with the same physical REF, release extents removed in their entirety, and update `nblocks`. Keep the same TRIM EOF until the last slice, then remove TRIM in that transaction. | Next work comes from extents still beyond the rounded EOF. The shrink publishes size and the cleared tail. A growing write waits for its trim. At most one crossing extent can qualify. |
| DEAD or PENDING | Reap one DEAD node with its outgoing refs, or promote a selected set of at most 16 eligible PENDING runs. The reaper can expose more DEAD work. A selected promotion earns credit at its own install. | Ref decrements and removing the DEAD entry are atomic. After a promotion, the next scan begins from the actual installed FREE/PENDING keys. |

An inode slice starts from its typed key interval with one lookahead item.
The crossing-extent search uses the existing 255-block lookback. Discard
repeated reads of ineligible work from the slice budget by indexing it at
mount and maintaining the index as markers change. A slice scans the bounded key interval and allocates metadata only. A pre-existing
ordinary shrink may still need one COW data block for its mapped partial
tail. A directory has no F5 orphan representation. An empty rmdir or
directory overwrite remains atomic, with the D8 inode range cut for large
xattr ranges and certified DEAD work when it detaches a subtree.
[V1 invariants F2, F5, F7, F8](../fs/breenfs-format.md#3-invariants)
[Current trim batch](../../kernel/src/fs/breenfs/ops.rs)
[Range cut](../../kernel/src/fs/breenfs/btree.rs)

Use a shrinking FS point edit for the slices. COW the path top-down and
fix the fences, drop empty nonroots, collapse a one-child root by
transferring its incoming edge, and leave other underfull nodes in place.
These edits remove keys or make same-size replacements. They need neither
sibling rebalancing nor splits. In a one-child root collapse, carry the
edge directly from the private parent and leave the child at its existing
address. Same-size replacements use the delayed REF ownership rules.
The current B-tree point editor can rebalance after deletion. This
specialization and small slice size are why the certificate below uses eight FS addresses per point edit. D8's 40-node
point allowance covers a general editor with siblings and splits. This is an
intentional DEV-39 decision about the recovery primitive.

### Publication and interruption

Prepare one candidate privately. Separate cleanup from
`prepare_commit_trimming`'s implicit all-orphan traversal. Stage only the
ROOTs changed by the candidate and the selected promotion, with automatic
allocation-time promotion disabled in the service. Settle SPACE through
the last generated head. Use the real allocator and production validation
for the selected candidate. An ordinary generation can fold in completed
cleanup if its combined private attempt fits the grants and certifies the
same post-image. A batch may pack independent work within a transaction's
aggregate limits. A batch cannot use its own uninstalled releases.

Publish data and metadata, flush, write both slots, flush, install and
retire grants together. Keep old roots and the old certificate until the
publication is installed. After a crash at a write cut, the slot protocol selects the preceding
or new generation. Its ORPHAN, TRIM, DEAD, ROOT, REF and PENDING items
describe one consistent state and the same recovery policy resumes there.
In particular, the TRIM ro-compat bit covers remaining TRIMs in any ROOT
including detached and read-only roots. A torn slot does not clear an
inode marker separately. Keep the main I/O-failure latch and unknown
outcome on a failed slot write or final flush. A private refusal changes
neither disk nor the visible operation. Retry transient ENOMEM through
the existing private retry path. [Publication code](../../kernel/src/fs/breenfs/commit.rs)
[V1 transaction rules](../fs/breenfs-format.md#25-transactions-commit-and-recovery)

For the next transaction of generation `T`, promote only releases with
`released_generation <= min(T-2, oldest_device_pin)`. A four-block node
released by `G` first becomes a candidate in `G+2`. If the only
needed ranges are one generation too young, a certified fence checkpoint
can publish the same roots at `G+1` with the ordinary flush/slot/flush
protocol, reusing the existing node addresses. The earliest promotion
candidate is then `G+2`. The fence writes only slots, so both
checkpoints protect the same live blocks under W1. Recovery step 3 accepts pointers with their
original generations at or below the selected generation. Use the fence
only to mature identified ranges.
[V1 recovery and reuse](../fs/breenfs-format.md#25-transactions-commit-and-recovery)

Under a live reader pin, wait for eligibility without holding the
mount/admission locks. Keep already
accepted work funded and keep ordinary grants above the hold. At writable
recovery, gate ordinary admission until the recovered state and its funded
service have been rebuilt. Device readers that predate that writer may
delay reuse. Start with the real pin bound and park the affected service
until the bound advances. This means eventual completion after blocking
pins drain. It adds neither an ENOSPC due to a pin nor a requirement for
existing read-only mounts to relinquish their references on demand.

## Certificate and reserve

### Per-publication cost

Use two quantities from installed FREE, `B = sum(length)` and
`U = sum(floor(length / 4))`. Count the change in both on allocations,
splits and coalesces. Allocate each service node from a run end so the
allocation costs exactly `(4, 1)`, including a node retired in the same
attempt. A data run may break a unit beyond the units occupied by its
payload. Check the two remainders at the proposed placement and prefer an
end or shorten the existing write part if necessary.
[FREE index and preserving allocator](../../kernel/src/fs/breenfs/space.rs)

The following bounds disk allocations and item edits in a certified
service transaction. It uses the v1 maximum of eight levels, internal fanout 441, and
at most 363 EXTENTs per leaf (16,336 usable bytes divided by 45 bytes per
extent with its slot).

- An ORPHAN or TRIM slice has at most 18 point edits, including INODE and
  TRIM. At eight COW addresses per shrinking edit this is at most 144 FS
  addresses, including discarded private addresses. ORPHAN final has four
  point edits and at most 32 addresses. A slice has at most 16 extent
  releases plus two crossing-extent reference adjustments. A retiring
  empty path can release at most eight node addresses per point edit.
- Each FS address copied may open up to 441 outgoing REF adjustments plus
  its own old and new address heads. Allow at most
  `443 * 144 + 8 * 18 + 18 = 63,954` such FS-side heads for a slice.
  (When a shared staged clone changes this count, it is ordinary ROOT
  creation, outside the service slice.) A DEAD step opens at most 441
  outgoing adjustments, plus its own retirement. A promotion has at most
  `16 * 4 = 64` external SPACE edits (one PENDING removal and up to three
  FREE edits per run). A ROOT replacement adds one external SPACE edit.
- A successful private preparation counts **actual** FS and SPACE addresses
  including splits, root changes and self-generated SPACE heads through
  closure. Let `K0 = floor(global_reserve / 4)` be the base unit hold.
  Limit a service transaction to `K0` total node allocations and
  `4K0` blocks. Apply the limit at allocation time. A maximum-height
  path still needs a successful preparation. Meter logical SPACE edits
  before acting, including unsuccessful trials.
  Use the per-transaction limit `4 * (63,954 + 1 + 64) + 8K0`. The first
  term allows four edits per external head, ROOT and promotion edit. With
  SPACE's single ownership, copying a SPACE node opens no child-increment
  heads. End allocations cause at most two FREE edits and a REF or
  PENDING edit. A rebalance can also retire a copied or private node.
  The second term budgets self-generated work. Enforce it directly at
  the edit hook, so successful preparation supplies the count even on a
  split/merge cascade where an a priori topology estimate is inapplicable.
  Use checked counters and charge reads and memory separately. Use
  cooperative preemption points between edits where the context permits
  them. Retire the attempt before a smaller retry. Bound the
  work array by 16 items and the per-attempt write set by the allocator
  limit. Reserve the actual peak workspace before issuing writes.
- If a 16-item attempt reaches either limit or the geometry cannot fit its
  addresses, halve the slice down to one item. Try an eligible certified
  promotion if that can make the next step fit. Final marker packets and
  a DEAD node's outgoing refs stay atomic. Charge attempts to the search,
  with at most five slice sizes in a choice. The same production
  prepare/settle path handles the one-leaf case and the split/merge case.
  Failed preparation supplies no certificate and cannot install.

The proposed certificate records pre-image identity (generation, ROOT
pointers and allocator version), ordered work and placement, start and
end `(B,U)`, peak actual debit, REF/DEAD/PENDING deltas, and the successor
identity. Check height, refcount and generation headroom through the last
SPACE edit. Retain the prepared first step or revalidate the identical
placement against the same pre-image. The theoretical per-step cap is
1,024 units (16 MiB of node writes) for the probes and 2,621 units
(40.953 MiB) on the bench. The respective SPACE edit ceilings from
the formula are 264,268 and 277,044. A step runs on its actual demand. A disk address reservation is
independent of the work and memory ceilings below.

D8 PR 4a's 96 FS-node/148,947 external-edit range-cut estimate and its
226-unit example use an illustrative `n=64, h=2` SPACE geometry. Main's
`certify_single_leaf_namespace` admits a private FS/SPACE leaf for namespace
edits. The recovery certificate measures settlement beyond that namespace case. Keep the legacy estimator as an optimization only where
the actual allocation stream has a certified bound. [D8 credit model](phase3-d8-deferred-edits.md#admission-credits)

### Completion and retained space

Use one deterministic certificate builder for the writer, writable
recovery and the full checker. Evaluate from a selected generation in a
private COW view. Reuse the production edit, reference, placement and
settlement code through a host adapter for the checker. A certificate
contains an allocation trace and a finite completion schedule, or the
equivalent checked bound for the same schedule. It is rebuilt from ROOT and
SPACE and uses no persisted cursor, hold ID or producer order.

Use a stable order by ROOT ID and local inode, picking ORPHAN before its
TRIM. Use a per-step bound for the DEAD work left outside the fixed
root-deletion witness. Walk outgoing references only for the DEAD node
being prepared. A reap removes
one node from the finite set of reachable nodes that can become DEAD,
even when it increases the number of DEAD keys. A child pointer lowers
the level, and a node enters DEAD only when its last incoming REF drops. When ordinary service and recovery differ because of a
live inode pin, certify recovery with that inode unpinned and separately
keep the live grant until it is eligible. While any mandatory work
remains, a promotion-only step must either raise FREE blocks with units
nondecreasing, or raise units with blocks nondecreasing. Select eligible
runs in installed key order and try a funded subset with that property.
Select a fence only after certifying that its immediate successor can
promote a specific immature set profitably.
With a funded next action and no blocking pins or I/O failures,
progress follows from two finite measures. Each non-promotion step reduces the
remaining work (count inode keys, final markers and the reachable DEAD
subgraph), and between such steps the bounded pair `(B,U)` increases.
Try the first writable inode slice, then the first DEAD item, then
productive promotion of the first eligible prefix of up to 16 runs.
Halve the prefixes on refusal. Try a fence for the first immature
prefix using the same promotion rule. Refuse certification if this sequence exhausts its choices.
Recovery reconstructs each certified synchronous action from durable
keys and generations. A synchronous schedule must preserve a funded
suffix at each cut. After handoff, a deferred DEAD step may wait for
the protected route or other certified work to return stock. A failure
to certify the synchronous schedule or handoff is a recovery-space
failure.

#### Pre-write certificate limits

Run the evaluator on the selected image before slot repair, a fence or
any other write. Use one **32 MiB (33,554,432-byte)** workspace for
certificate construction and retained replay, above the baseline mount
state. Charge actual reserved bytes including allocator rounding, the
work stack, decoded nodes and read buffers held by the evaluator,
copied or overlaid ROOT/SPACE state and indices, REF heads, failed trials and the
replay descriptors. A read-only view of the baseline mount indices can
be shared. Private copies count against the workspace. Stream typed ranges
and keep only the current 16-item input, the settled private successor
overlay, and compact step receipts. Retire superseded nodes and trial
buffers when they become unreachable. Keep any still-live private nodes
in the overlay and charge them until retirement. A simulated install
cannot flush scratch state to the device. Bound bytes at acquisition
and refuse certification at the limit, even when a disk allocation cap
would allow a larger batch. Current main's private transaction and mount
SPACE vector are inputs to account for, so their existing lifetimes
cannot be used as a memory bound.
[Transaction state](../../kernel/src/fs/breenfs/txn.rs#L276)
[Mount SPACE walk](../../kernel/src/fs/breenfs/recover.rs#L248)

The writable-v1 evaluator certifies the traced ORPHAN/TRIM schedule,
any required fixed root-deletion route and their joint stock commitments.
For the remaining DEAD work it checks the per-step space and work
bounds, including the successor floor test for each step it prepares. It uses
the selected image's ROOT and SPACE census and prepares the bounded
prefix. To admit writable handoff it certifies either installed stock
at or above the recursive floor or a funded sequence of non-decreasing
steps that reaches the floor. The evaluator must validate the complete
sequence before writing, including funding to restart at each installed
cut. Finish mandatory synchronous replay, including any protected
deletion suffix, within the existing replay limits. If the handoff cut
is still below the floor, give the certified rebuilding sequence
priority and block competing writer grants until it reaches the floor.
Without the required certificate, use RS1 and recovery-space EIO for
writers and keep explicit read-only access.
[Legacy images](#legacy-images)

For a single evaluation, cap the additional work at **16,384 attempted
steps, 4,194,304 logical item actions and 524,288 metadata-node fetches**.
One item action is a key examined by a search or range scan, a logical
edit or an outgoing edge processed. Count repeated visits and failed
attempts. Count backing and private node fetches, including cache hits,
before dispatching the read. A fetch reads at most one 16 KiB node.
Include the evaluator's initial census, dependency checks and tried
prefixes in the same meters. Existing structural mount validation and full checker's data CRC pass retain their own
costs. Counters use checked arithmetic. A successful plan also bounds
synchronous replay by the same step, item and fetch limits. The DEAD
tail handed to the worker is governed by the per-step caps. Reuse the prefix receipts
through synchronous recovery and validated handoff to the worker.
Bound cold restart at crash cuts by accumulating suffix costs
backward on the receipts. Include a conservative ceiling on startup
cursor/index reconstruction at any successor and charge each step's
fetches without cache credit. Track maximum step workspace and maximum
retained overlay bytes over the same suffix, including rebasing the
overlay on an intermediate installed image. Rebuilding a certificate
must fit the byte and work ceilings without depending on prior
scratch memory or warmed reads. Resource-limit exhaustion is a
recovery-space certification failure.
A transient allocation failure while obtaining the charged workspace
returns ENOMEM before evaluation or writes. For evaluation and
synchronous replay together, charge up to 8,388,608 item actions and
1,048,576 fetches, plus the baseline reads and writes for at most
16,384 synchronous publications. A validated handoff ends synchronous
replay before the remaining certified work runs in the worker.

For the worker after handoff of a cut with 4,096 DEAD nodes, model
single-node reaps with sparse outgoing references and a warm SPACE
working set.
Model two cold and 30 warm node fetches and 48 logical item actions per
DEAD node, including its share of census and promotions. At 100 µs per
cold 16 KiB fetch, 0.50 µs per warm fetch and 0.25 µs per action, forecast
**0.93 s** of scan and edit work (131,072 fetches, 196,608 actions)
before charging publications. Applying the cold rate to the fetch
ceiling gives 53.48 s per evaluation at those rates. Actual I/O or scheduling can take
longer. The DEAD-only cut can hand off after certification and slot
repair. An ORPHAN/TRIM cut that publishes synchronously also pays per
publication, for example about 3.51 ms for two at D7's 1.753 ms
reference, plus replay work. Measure the counts, peak bytes,
evaluation time and time to writable admission in the D10 build. A resource
refusal leaves read-only access to the selected image.

DEV-39(2) heap correction. E1-9 replaced the fixed heap with slabs,
span arenas and vmap backed by buddy frames. The limit above still
applies alongside baseline mount state.
[Kernel allocator](../../kernel/src/memory/heap.rs#L1)

For each dimension `x in {B,U}`, let `p[i,x]` be a step's maximum debit
before publication, and `d[i,x]` its signed start-to-finish debit.
Include bridge and promotion steps. A promotion step must take its
own allocations from starting FREE. Even if a merged run includes
space already FREE, the allocator picks addresses from the
original FREE runs. Charge the allocations before calculating the
changed run shapes. Its FREE credit is the actual
coalesced increase after install. Use terminal floor
`E = (4 blocks, 1 unit)` for completion by itself and the terminal
cut's scaled hold `(H_B,K)` for a continuation that must restore it.
For a deletion route use the remaining roots' recursive floor together
with any applicable completion demand.
With `F` the applicable terminal floor, the starting stock is

```text
L[x] = max(0, F[x] + sum(d[j,x]),
           max_i(p[i,x] + sum_{j<i}(d[j,x])))
```

At step `i`, earlier steps have changed stock by the negative of their
cumulative debit. Subtracting that debit from the starting stock leaves
at least the prefix demand in the formula. The terminal term leaves the required stock
at completion. This prices only the prepared steps in their traced geometry and order.
Equal `(B,U)` counters can describe different COW placements and SPACE
closure costs. Check
that placements are possible from the actual post-image, including any
two-generation constraints. An empty cleanup schedule with no restoration requirement
has floor `E`. It gives no funding for a new mutation.

For retained copies, classify each old address at the point COW releases
its edge. If its effective refcount remains positive, exclude it from
return credits. Follow incoming/outgoing edges through DEAD and
PENDING before crediting reuse. Track the new FS nodes and net live
SPACE growth that survive completion as permanent debit. Exclude data retained by another owner from release credit. Count a
shared live data REF once. Temporary allocations also appear in peak demand and in the
generation where they return. The shared-orphan probe has at least
three units of permanent FS-node debit. If the rest of its completion
were net neutral, that alone would raise the terminal floor from one to
four units. Add no separate surcharge for a retained allocation already
included in the trace.

A snapshot/clone barrier prices its exact candidate post-image before
incrementing the published root pointer or returning an ID. Compare
both unsatisfied work and the old/new completion demand. The read-only
snapshot can keep original paths and extents live. The writable clone
adds its own ORPHAN/TRIM keys to the work set, even if their first root
address is identical. Reprice both roots with lazy edge increments in
the evaluation. Apply the same test to writes, metadata edits, root
deletion and staging when they affect sharing, debt, placement or
SPACE closure. Charge a
release's eventual credit only after its publishing generation, the
quarantine delay and installed promotion.

#### Foreground certificate work

With no ORPHAN, TRIM or DEAD work in the installed, open or frozen
state and no root-deletion obligation, ordinary admission uses the
stock and placement guard. With debt, reuse a checked suffix if the
candidate preserves its recorded inputs. Compare the generation and
open/frozen prefix and check the candidate's changed keys, COW paths,
FREE ranges and placement choices against the suffix's dependencies.
Include read and write dependencies, allocation ordering and the
conditions for SPACE closure. A constant-cost version match suffices
where the certified inputs are unchanged. Any unestablished dependency
is a miss. For example, two FREE runs of lengths one and three have
`(B,U)=(4,0)` whether adjacent to an eligible four-block PENDING run or
isolated. The promotion may credit two gross units in the first
layout and one in the second. A counter-only recheck cannot carry that
credit.

On a miss, prepare the candidate outside mount exclusion, then
reprice the traced prefix through the fixed deletion route where
required and check the settled successor's stock floor. The 16-item slice and stock
limit impose a common budget for
the extra admission work, including dependency probes, SPACE
settlement, recursive route pricing, candidates that fail, and the ordered exact
attempt after a speculative miss. Let `Q = min(K0, 4096)`. Allow at
most `Q` slice attempts, `16Q` logical item actions and `8Q + 8*16`
metadata-node fetches per admission. Use the mount definitions for
action and fetch charging. A slice is one of the bounded service
attempts above, including a root-removal, promotion or fence attempt.
Account before work even when parsing or chasing a sibling for a
failed edit. Each fetch decodes at most a 16 KiB node. These are hard
meters, not fanout estimates. In particular, a 16-item attempt with
large REF fanout can use up the item budget before reaching its
allocation cap. At rig `K0=2621`, the ceilings are 2,621 attempts,
41,936 item actions and 21,096 fetches. A data-write part has one
budget, and a deferred-to-exact fallback shares the original budget.
An ordered retry may drain already admitted work outside exclusion
and uses the same counters. A generation mismatch calls
for the bounded ordered retry or refusal before visibility. Budget
exhaustion refuses an uncertified candidate after the allowed retry.
Charge the bounded named-root pricing work as described below.
Enforce its root-count and work limit at snapshot or clone creation.
DEV-230(1) confines pricing-limit errors to creation. A funded write
must pass this gate. Pricing outside the certified range is open below.
No backlog length or scaled hold can raise these limits. A legacy mount
may use its larger evaluation budget and retire debt before taking
mutations that would need a new certificate.

A replacement certificate must fit the mount limits, including the
reusable suffix. Retain a suffix only with its exact dependencies and
checked prefix debits. A fresh evaluation may stop when it reaches a
verified suffix. Meter changed-input checks and prefix/suffix joins
with the same counters. Use the ordered path or refuse before intake
if the private attempt cannot certify the candidate within budget.
[FREE coalescence and promotion](../../kernel/src/fs/breenfs/space.rs)
[SPACE closure](../../kernel/src/fs/breenfs/txn.rs#L1390)

DEV-39(2) context correction. Current x86 main enables interrupts before
syscall dispatch, so the existing BreenFS cooperative point can yield
when rescheduling is requested and the caller is sleepable at its
single-brake baseline. This corrects the audit T1 assumption for this
path. It does not bound elapsed admission time or permit yielding in
IRQ-masked or nested-brake sections.
[x86 dispatch](../../kernel/src/syscall/handler.rs#L211)
[BreenFS cooperative point](../../kernel/src/fs/breenfs/preempt.rs#L8)
[Park contract](../../kernel/src/task/park.rs#L252)

### Ordinary hold, releases and D8 custody

Keep the superblock reserve `G = global_reserve` and base unit hold
`K0 = floor(G/4)`. Let `M` bound one maximum cleanup step's debit in
the certified geometry. With the recursive floor `(F_B,F_U)` for the
current named roots, hold `K = max(K0, F_U + M)` actual units and
`H_B = max(G, F_B + 4M)` gross blocks apart from ordinary allocation.
On the rig `K = max(2,621, F_U + M)`. Even when ordinary allocation
stops at the hold, eligible cleanup has a step's starting stock
above the deletion floor. Certify any continuation that must restore
the margin before admitting the step. Admit debt only
if the joint schedule fits within `(H_B,K)` and can execute in the
candidate's FREE geometry. The planner charges
cross-generation runway and retained copies inside it. If actual
closure or total required debt exceeds the budget, use ordered exact
admission, then refuse if the candidate still cannot be funded. Charge
`L` for the actual joint schedule, including outstanding cleanup,
within the hold. Derive the scaled hold from the selected ROOT and
FREE state at mount and recompute it on snapshot or clone creation
and deletion and whenever a settled change reprices the floor or
step bound. Publish the in-memory value with the matching state.
The rig's base hold is 2,621 units. The 1,800-extent image is the
required recovery case at 1,024 units. Its old 1,826-unit preparation is the main
baseline, with the bounded schedule to be exercised in slice 2.
An eight-level path with sharing at each level can open up to
`8*441=3,528` outgoing increments in one edit. The count alone cannot determine
its node debit. Include the actual SPACE closure under both the
allocation and work meters before accepting even a one-item slice.

On the live mount, account for open and frozen grants, queued exact
and deferred producers and the services together. Durable recovery
budget sits inside the block and unit hold. A live grant for the same
service work is a claim within that hold. Deduct separately only
ordinary or releasing mutation grants outside that claim. For #3514
in D8 PR 4, allocate a pinned victim's cleanup grant before making
the last link disappear and transfer it to the durable victim
identity on install. Writes to that open victim must update its debt. Final close wakes the funded
service. Counts and retirement change in one installation with the
FREE index. This retains one source of accounting across DEFAULT and
staging roots and keeps recovery funds unavailable to a competing
allocation. If the D8 fast path cannot certify the prospective debt
and fund its live charge, use ordered exact, draining earlier queued
work outside the exclusion. Exact can succeed by deleting a closed
victim or settling eligible predecessor work without leaving excess
debt. With pinned victims, exact has the same required post-image
certificate. Recovery takes funded work before competing ordinary
allocation. The same cap applies to exact and deferred producers, whose identities
are absent from the checkpoint.

Do the pressure retry and any re-certification before visible namespace,
size, page or overlay changes. This is an admission invariant, including
scratch replay over a frozen generation. Validate open/frozen generation
IDs and credits together. The exact path holds an ordered barrier
and prepares outside the lock when a speculative bound cannot protect
that prefix. In the sustained unconstrained path keep the guard on
counters and reuse valid proofs. Optional inode time touches follow the
same allocator; defer an unfunded touch rather than failing a read.
Multi-part writes grant each part before page publication. Mapped
writeback takes the same grant before copying data into the pending
generation.

A release whose complete sequence has a positive net debit in either
blocks or units is charged to ordinary headroom above `(H_B,K)`.
A shared unlink can have a positive debit even after cleanup and
promotion, because the sharing root keeps the old paths and data
live. Evaluate the entire sequence on installed post-images. A
release may temporarily dip below the hold only if a priced
continuation from that same checkpoint restores both dimensions.
That continuation accounts for pins, mandatory work and T−2
eligibility, and runs before competing ordinary grants. It must also
pass the per-step stock check when each ordinary step installs. A pending
release supplies credit at its certified install. Main's gross block gate
still applies to the triggering request.

#### Funding root deletion

Price a witness for each durable named root that can be deleted after
its mount claims are released. This includes mounted snapshots, clones,
attached staging roots, and the named active root. Exclude the permanent
default ROOT (ID 1). Main's selection and mount checks still govern
execution, so a busy root returns EBUSY. DEV-236 and DEV-237 set
the constant route price at the volume's maximum geometry. The route
includes ROOT removal, the tree-root REF drop, SPACE settlement and
the bounded reap of the dropped parent if it went DEAD. The length
is independent of snapshot divergence. A REF decrement by itself gives
no free-space credit.

Price the post-create hold from the settled candidate's ROOT count,
including the new ROOT, and account for sharing and cleanup obligations.
Snapshot or clone
creation returns ENOSPC only when the scaled hold cannot be funded.
Return EAGAIN before visibility if adding the root would exceed
the pricing budget below or the ordered retry runs out of work before
it can decide whether the hold fits. Keep route pricing,
prior cleanup and any hold-restoration obligation in one prefix budget
so a generation or grant is charged once. The route ends when ROOT/REF
removal is durable, no dropped DEAD parent remains, and the installed
cut funds the remaining roots' floor. The completed route
returns the removed ROOT's hold. Descendant DEAD work and PENDING
promotion use the ordinary per-step stock check.

DEV-39(2) admission detail. Snapshot and clone creation use a
retryable EAGAIN for the pricing limit or when work ends with funding
undecided, because neither result establishes a space shortage.

The grant and the installed debit are distinct. The calculations below
record the earlier exact-price examples. The production route uses the
[DEV-236 stock bound](#dev-236-maximum-geometry-stock).

1. Main's snapshot-delete branch calls
   `reserve_metadata(&[2], 1, false, false, DeleteSnapshot)`. The
   estimator uses at least `3*4*(h_f+2)` FS units plus the uncopied
   path. If their sum is `c`, the SPACE charge is
   `min((3c + shared)(h_s+1), 2n_s+h_s)` units, using FS and SPACE
   root levels `h_f,h_s` and SPACE node count `n_s`. The clean
   standalone grant is therefore `4*(c+SPACE)` blocks.
   `reserve_namespace` takes the maximum of this and the combined
   unpaid grant. Price the latter if the prefix has it, or drain
   earlier accepted mutations before attempting the clean grant.
   `DeleteSnapshot` tests gross uncharged blocks and can draw on
   `G`. At `B=4`, even the minimum 24 FS units (96 blocks) denies
   the request before SPACE overhead. D10 keeps this gate, so its
   deletion oracle strands main on units with gross blocks above the
   grant (check-first case 3b).
2. Deletion itself allocates no FS path. It queues one ROOT removal
   and a tree-root REF drop. Settlement edits ROOT, then replaces
   REF or removes it and adds DEAD, then closes the SPACE-generated
   FREE, REF and PENDING edits. Count addresses allocated during that
   closure, including a retired private address. If the last
   incoming REF disappears, price DEAD removal and its outgoing REF
   drops before the first productive promotion. An internal DEAD step
   needs up to `2*441+2=884` external SPACE item edits by the
   reaper's estimate. A promotion of up to 16 runs needs at most
   64 external edits before self-generated SPACE work. Price those
   steps in the same engine and count T−2 fences as slot-only
   advances. Compare actual credited blocks and units with the
   allocations made by the promotion. Require a gain in either
   dimension with the other nondecreasing. A fence or a grant
   estimate by itself cannot certify a gain.
3. For the rig's clean level-1 starting geometry, use the worst
   two uncopied nodes on object 2. Then `c=38` and the 79-node
   SPACE tree caps the standalone grant at 788 blocks
   (`4*(38+159)`), including the shared-path case. For scale,
   a route with one delete, one reap and one productive promotion
   whose individually metered SPACE debits
   stay at or below 159 units requires at most
   `3*159=477` units (1,908 blocks) before promotion credit.
   Matching that envelope needs `max(788,1908)=1908` gross blocks
   and 477 usable units. SPACE may change shape after deletion, so
   159 is an illustrative per-step envelope to check on each
   successor. Any subsequent work uses its own funded continuation.
   The pristine census supplies the price example alone.
4. The example envelope fits the existing `(10485,2621)` rig
   hold, leaving 8,577 gross blocks and 2,144 units before other
   debt if charged at its full 1,908 blocks and 477 units. The
   exact lower bound for a candidate is the joint peak
   `(L_B,L_U)` from the prefix recurrence, adding the main gross
   grant as a block demand at the deletion step, without debiting
   its unused estimate. Before the first productive promotion, a
   route with debit `D` for delete, `R` for the dropped-root reap and `P` for
   promotion and its settlement requires `D+R+P` usable units
   with no earlier credits. Its gross demand is at least the
   maximum of the delete grant and `4*(D+R+P)` blocks. Test
   actual placement and include the recursive terminal stock in the
   route's certificate before admission.

DEV-39(2) grant correction. Main prices the generic object-2 FS
path for its gross gate, while D10's protected node debit must
price the SPACE-only delete and successor work, because ROOT lives
in SPACE and deletion defers subtree reaping.
[VFS delete caller](../../kernel/src/fs/breenfs/vfs.rs#L6985)
[Grant calculation](../../kernel/src/fs/breenfs/vfs.rs#L9158)
[Release ledger](../../kernel/src/fs/breenfs/reserve.rs#L153)
[ROOT removal](../../kernel/src/fs/breenfs/ops.rs#L1531)
[Reap grant](../../kernel/src/fs/breenfs/txn.rs#L987)
[SPACE settlement](../../kernel/src/fs/breenfs/txn.rs#L1390)

DEV-39(2) eligibility correction. Price by durable ROOT because detach
drops the in-memory mount claim without removing the ROOT or funding
another grant.
[Mount claim](../../kernel/src/fs/breenfs/vfs.rs#L698-L719)
[Staging detach](../../kernel/src/fs/breenfs/vfs.rs#L3750-L3767)
[Delete admission](../../kernel/src/fs/breenfs/vfs.rs#L6976-L6986)

##### Snapshot-deletion work limit

The ROOT removal and its REF drop are bounded edits. When that drop
removes the last incoming reference, the old tree becomes DEAD. Reaping one node drops its
outgoing references, so it can make more nodes DEAD. Live writes that
COW shared paths can turn old descendants into nodes whose only incoming
edge is from the snapshot tree. The complete deletion witness can
therefore grow with divergence even when the volume has ample FREE
blocks and usable units.
[ROOT removal](../../kernel/src/fs/breenfs/ops.rs#L1529)
[DEAD reaping](../../kernel/src/fs/breenfs/txn.rs#L987)
[COW and outgoing references](../../kernel/src/fs/breenfs/txn.rs#L1041)

The previous full-walk design repriced an invalidated witness within
the same 2,621 attempts and 41,936 item actions as the write that
caused the miss. Before any
other charges, that item budget can cover at most 873 nodes at the
mount forecast's 48 actions per node, or 47 steps charged at the
internal-node envelope of 884 SPACE edits each. A 4,096-node sparse
completion at that forecast needs 196,608 actions (4.69 times the
foreground budget) and at least 4,096 reap attempts. These are work
envelopes. The point at which a workload sees a miss depends on the
tree and the reusable dependencies.

DEV-226(3) adopts the fixed witness and per-step certification of the
remaining DEAD work. A witness miss spends the foreground budget on the
fixed route and the settled successor's stock check. The implementation check
invalidates placement in a fixed 4,096-node divergence case with funded
stock and requires the write to complete within the existing meters.
Delete the snapshot and restart at a cut with descendant DEAD work.
Require the certified worker to continue through that cut.

##### Per-step stock invariant

Apply the constant charge to the durable named ROOT count in the
**settled successor**.
Use its SPACE root level and reachable node count, the actual FREE
runs, and the witness dependencies. Check each route transaction
against its step share and the retained stock for the rest of the
route and the remaining roots. Use `F_B,F_U` for the recursive block
and unit floor. Charge route checks to the same admission or
recovery work meters.
Only one route spends the hold at a time. The gross delete grant
contributes a peak block demand. Meter actual debits through SPACE
closure and credit only releases installed as FREE. Reuse a price
only with a certificate for the same route dependencies, SPACE level and node
count. A fast-path admission still computes its own post-step stock
from the certified settled effects. If those effects or dependencies
cannot be established, prepare and settle the candidate within the
admission meters.

Before changing visible state or writing a reap, promotion, trim,
orphan step or admission, including ordered exact, check the stock of
its own proposed installed successor. If service is folded into
another publication, certify the combined successor and charge each
step's allocations before any of the publication's own credits.
Use the uncommitted candidate's settled FREE counters, with outstanding
claims charged once. For an ordinary step starting at or above its
floor, require `B_after >= F_B_after` and `U_after >= F_U_after`.
From below the floor, a rebuilding step may install only if
`B_after >= B_before`, `U_after >= U_before`, and neither component of
the successor floor rises, including any increase priced from added
roots or debt. Equality permits a slot-only T−2 fence inside a
finite certified schedule. Check installed FREE before and after,
and keep the certificate's stock available against competing claims.
Retain the step's own certified grant as its restart funding at
that cut. Its peak placement comes from starting FREE before the
step can earn credit. Reconstruct the grant from the durable cut
without relying on a pre-crash reservation or later releases.
The schedule retains a funded suffix from each successor until it
reaches the floor. A failed service step defers with its work still
queued. A refused admission leaves the installed geometry and witness
intact.

Line 783 supplies the fixed-price oracle. At 2,621 units, thirteen
159-unit reaps leave 554 before credit. A fourteenth
has enough stock for its own 159-unit allocation, yet would install
395 units against the second root's 477-unit floor. Defer at 554 and
keep that DEAD item. This is a fixed arithmetic trace for a host
fixture. It gives no disk-image reachability estimate.

##### Progress at the floor

Only the DEV-225(4b) route may spend stock below the floor.
Where a durable named root exists, deferral retains its price and
funding. A certified route's placement trace funds ROOT removal, the REF
drop, SPACE settlement and the reap of the dropped parent if needed.
Once the root can be deleted, the route can execute without an intervening
ordinary grant or descendant reap. DEV-238 returns the removed root's hold
once the removal is durable, the dropped parent is gone and the installed
cut funds the remaining roots' floor. A net FREE gain is unnecessary.
Uniquely owned space returns through ordinary PENDING promotion after
the required fences and under the per-step floor.
Wait for any blocking device pin to drain outside mount exclusion.
Mounting, attaching, detaching or releasing a view can change which
route may run. The claim change alone leaves the floor unchanged.
For a staged root priced at `(1,908 blocks, 477 units)`, a 159-unit
reap from 554 units must defer at 554 with the root either attached
or detached. Its successor would have 395 units.

Certify the finite route and its restart suffixes before entering
it, including the stock at return to ordinary service. Once a route
crosses the floor, its certified
suffix has priority over competing grants and unrelated service.
Each publishable cut must allow the evaluator to reconstruct a
funded suffix from the durable ROOT, REF, DEAD and PENDING state
within the existing mount limits. Complete a protected deletion
suffix before writable handoff. Keep its stock reserved until the
terminal checkpoint installs with the recursive floor funded.

Retry deferred maintenance on the installed result. It can proceed
when its own new successor passes the check. Ordinary allocation
can still return ENOSPC if the returned stock falls short of the
request or its hold, or if no eligible named root remains
and no certified step can supply the requested stock. A
DEAD backlog on its own creates neither a requirement to delete a
root automatically nor an error on a previously accepted write.
With no durable named root the route floor has no deletion charge.
The synchronous ORPHAN/TRIM schedule and its funding remain mandatory.
Admission preserves that schedule even when optional DEAD service
defers. Unlink, trim and orphan service below the floor must pass
the rebuilding rule.

##### Recursive funding and scaled hold

At the first productive promotion of each root's route, require the
installed terminal stock to fund the recursive floor of the
remaining named roots in that cut's settled geometry. Include that
floor as a terminal requirement in the prefix recurrence before
entering the route. Price one bounded route per durable named ROOT,
including busy roots priced with their claims released. In each
dimension, let `p_r` bound the prefix peak of that route, including the
gross grant in the block dimension, and let `d_r` bound its net
installed debit, using `d_r=0` for a net gain. Use checked route
bounds that cover the settled cuts at which the root can be removed
after preceding deletions, including SPACE closure and placement.
At execution, check the actual settled route and its terminal floor.

Sum the route debits in deletion order and include each route's peak
over the preceding sum. To support any choice of next root in the
same pass, charge the sum of nonnegative debits plus the largest
within-route excess over its own debit:

```text
F_x = sum_r(d_r) + max(0, max_r(p_r - d_r)),  x in {B,U}
```

In any order, the debits before a route are bounded by the sum with
that route's debit removed. The total also bounds the terminal
debits. Once a route completes, removing its term and checking the
remaining bounds leaves the next floor funded. An empty root set
contributes `(0,0)`. Carry admitted route bounds through a deletion
unless a replacement bound fits the same settled successor. A full
pricing pass examines one route per root and folds its two pairs of
prices, so its work is linear in the number of roots. Reuse checked
route bounds where their dependencies hold.

Charge cold preparation of each route against the fixed work meters.
A delete and productive promotion require at least two step attempts
per root. A route that also needs the dropped-root reap and one T−2
fence has four successful steps, with failed preparations charged
separately. The attempt meter alone allows at most
`floor(Q/2)` named roots (1,310 on the rig, 512 at
`K0=1,024`, and 2,048 at the maximum `Q=4,096`). If each route
requires four steps, the upper bound is `floor(Q/4)` (655 on the
rig). These ceilings precede any other admission work. On creation,
also check the sum of the per-root attempt, item-action and fetch
bounds with the candidate and ordered retry work in the same meters.
Admit only route bounds whose later checks leave room in those meters
for a space-funded write and its ordered retry. When certificates
cover a range of settled cuts, charge their worst recheck in that
range. Exhaustion refuses snapshot or clone creation with EAGAIN
before ROOT or REF publication. It imposes no count check or
count-based error on ordinary writes. The pre-write evaluator uses
its own larger meter for existing images.

**Open review Major under DEV-39(2) and DEV-230(1).** Creation charges
the worst recheck only within the cuts its certificate covers. Ordinary
file data allocations add REF entries during SPACE settlement, and an
insertion that splits the root can grow the tree without adding a named
root. A successor outside the certified range misses the certificate
and uses the write's fixed meters, including for the ordered retry.
The reported `f_bavail` measures stock above the installed hold. It can
be positive even when the successor cannot be priced within the write's
budget. For example, if 1,000 roots fit the creation attempt, item and
fetch budgets and the split needs 22 fetches per root, the recheck needs
22,000 fetches against 21,096. This is a conditional budget example.
The admitted root count and the split's actual fetch cost have not been
established on a disk image.
[Data allocation](../../kernel/src/fs/breenfs/txn.rs#L875-L884)
[SPACE REF settlement](../../kernel/src/fs/breenfs/txn.rs#L1409-L1439)
[Root split](../../kernel/src/fs/breenfs/btree.rs#L1504-L1531)
[#3523](https://github.com/ryanbreen/breenix/issues/3523)

The coordinator must decide which cuts creation must certify for the
life of a named root, or which phase renews coverage before the writer
reaches an uncovered cut and what hold remains valid through that
transition. The ruling must keep the pricing-limit error at creation
and preserve the installed floor and restart funding. The production
check must drive a deterministic SPACE root split on an ordinary write
with an admitted root set and sufficient block and unit stock. It must
verify the write and the new certificate install, while creation past
the certified work limit fails before ROOT or REF publication.

In the 159-unit example, the promotion spends 159 units and credits
159 units at install, so the route's net unit debit is `159+159=318`
for delete and reap. The peak including the promotion is 477.
A productive promotion that credits 637 blocks after spending 636
also leaves a net route debit of 1,271 blocks. The unit floor for
this fixed trace is `F_U(N) = max(477, 318 + F_U(N−1))` for
`N >= 1`, with `F_U(0) = 0`. Thus `F_U(N) = 477 + 318(N−1)`
for a nonempty set. Pricing only the first route at 477 would
leave 159 units for a next route that needs at least 477.

The cleanup margin bounds the step's allocations through SPACE closure
before any installed credit. For the single DEAD reap in this
example the step has up to `2*441+2=884` SPACE item changes and
allocates no FS nodes. The level-1, 79-node SPACE price gives
`min(884*(1+1), 2*79+1) = 159` node units, or 636 blocks
(2,605,056 bytes). Use 159 only where the prepared step or its
certified geometry bound verifies that price. For other geometries
and ORPHAN, TRIM or promotion steps, include the FS and SPACE
allocations in the certified step bound, up to the service ceiling
of `K0` units. Use the maximum applicable bound. Prepare and meter
the step in starting FREE and check its repriced successor before
publication. A change in SPACE level or count can raise the bound.

For these fixed receipts the recursive floor is 2,385 units at
seven roots, 2,703 at eight and 3,021 at nine. Adding 159 gives
ordinary holds of 2,621, 2,862 and 3,180 units respectively. The
eighth root raises the hold by 241 units above the base, or
3,948,544 bytes. Each subsequent root adds 318 units (5.21 MB).

DEV-39(2) block accounting detail. Reserve the four blocks per margin
unit in the gross hold too, because a large gross route grant can
make `F_B` bind independently of `F_U`. Keep the on-disk `G` and
main's gross grant gate. Check both holds in the settled FREE geometry.

For the round-three review's 717-node geometry, hold the example's
unshared delete input `c=38` and apply the delete, single dropped-root
reap and 64-edit promotion estimate terms at that geometry. At level
2 the terms are `342+1,436+192=1,970` units. At level 7 they are
`912+1,441+512=2,865` units. These are grant-based envelopes for
comparison. If the settled route price were 2,865 units and 11,460
gross blocks, add the certified cleanup margin for that geometry
before computing the holds. Settlement and the recursive terminal
commitment determine the actual route price.
[SPACE grant estimate](../../kernel/src/fs/breenfs/reserve.rs#L53)

A more conservative first-window example from round three is a
reap-only comparison. Its three illustrative debits of 159 units at
79 nodes and level 1, 481 at 237 nodes and level 7, and 1,441 at
717 nodes and level 7 total 2,081 units. Adding the reap estimate
at the third trial's input geometry gives `1,441+2,081=3,522` units
(14,088 blocks). That is the trial debit plus a single reap estimate.
For a certified range of cuts, use the full witnessed floor on each
settled successor instead.

DEV-39(2) grant correction. The current fresh-commit reap grant
prices up to sixteen nodes. D10's route prices one dropped-root reap
because its witness has that single step. The two prices can hit
the same topology cap.
[Reap grant](../../kernel/src/fs/breenfs/txn.rs#L987)
[Quarantine eligibility](../../kernel/src/fs/breenfs/space.rs#L706)

##### Cleanup when ordinary allocation is full

At the eight-root boundary `U = K = 2,862` and `F_U = 2,703`.
Consider `B = 20,970` with no outstanding grants and a descendant DEAD
reap whose price stays at 159 units. The reap allocates 636 blocks
and can install at `(20,334, 2,703)` with no immediate FREE credit.
Both deletion floors remain funded. Before running it, certify the
continuation, including a slot-only fence if needed and a productive
promotion using eligible PENDING. In the fixed fixture, the promotion
allocates another 636 blocks (159 units) from starting FREE and
credits 1,276 blocks (319 units) at install. The resulting
`(20,974, 2,863)` restores the margin and makes four blocks available
to ordinary allocation. The same eight ROOTs are present. For an
unlink that borrows this space, certify the restoring continuation
before changing its name or link state. Apply the restart and
writable-handoff checks to each installed cut.

With the same route receipts, a protected root deletion starting
with the margin can carry it through its first productive promotion.
For example, the first deletion leaves `2,862-318=2,544` units,
which is the seven-root floor of 2,385 plus 159. Include that
terminal commitment when pricing the route from the full hold.
The margin permits cleanup before any deletion is needed. This
worked host case assumes the fixed receipts and enough eligible
PENDING for its promotion. Its disk-image reachability remains
unverified.

Main's release and reap grants check gross blocks. Its ordinary
grant and availability also use the gross count, so main admits an
ordinary allocation at the start of the fixture and reports 10,485
available blocks. The check-first case uses that difference.
[Main grant ledger](../../kernel/src/fs/breenfs/reserve.rs#L145-L170)
[Main reap caller](../../kernel/src/fs/breenfs/vfs.rs#L6123-L6134)

The four remaining round-five implementation follow-ups are tracked
in [#3522](https://github.com/ryanbreen/breenix/issues/3522).

## Legacy images

If slot and tree checks pass but the bounded evaluator cannot certify
a writable schedule, `breenfs-check --full` reports
`error RS1 recovery-space ...` and exits 4. Include the selected
generation, failing step or bound, `B,U` and the failed demand. Kernel
writable recovery returns EIO at the distinct `recovery-space` stage
before any device write, including slot repair. An explicit read-only
mount still selects and exposes the image. Select the checkpoint by
v1 recovery rules without a space-based fallback to an older generation.
A legacy image below the ordinary hold needs a certified schedule.
If its handoff stock is below the recursive floor, the schedule must
reach the floor by certified non-decreasing steps under DEV-229(1).
Keep competing grants blocked while that sequence runs and keep
ordinary grants subject to the scaled hold after it completes.

Both legacy cuts start at `U=0`. #3511 has neither PENDING nor DEAD
and v1's ring blocks supply no spare COW node. For line 762's generation
3, the saved image contains four PENDING runs of 4, 12, 4 and 8 blocks,
each released at generation 3. A fence can age those seven units.
The proposed service funds promotion metadata from starting FREE, so
it rejects this cut. V1 permits taking eligible PENDING within a
transaction. A different design could try a fence followed by
same-transaction borrowing on the line-762 image, if private preparation could certify
the available units and SPACE settlement. That possibility does not
help #3511. Previously acknowledged data stays accessible via
read-only recovery. The read-only census is in
`~/Library/Caches/fastr-rollout/2026-12-03/d10/probe-space-shapes.txt`.
[Issue #3511](https://github.com/ryanbreen/breenix/issues/3511)
[V1 allocation invariant](../fs/breenfs-format.md#3-invariants)

DEV-225(4a) supersedes DEV-221(1)'s checker/mount outcome pairing
for these cuts. The two writable EIO outcomes remain EIO, and the
full checker now reports recovery space as the cause. The writable
contract changes with the same v1 bytes, features and constants.
Older writers may still mount v1 writable and violate the invariant.
A future downgrade barrier could use a new ro_compat bit, which
older kernels already interpret as read-only. That is outside D10.
[Feature handling](../../kernel/src/fs/breenfs/recover.rs#L107)

## Production changes against main

For a fixed state, subtract outstanding block grants and node-unit
grants once to obtain uncharged `b,u`. Use the main block allowance
`A_main = max(0,b-G)` and the new ordinary allowance

```text
A = min(max(0,b-H_B), 4 * max(0,u-K))
delta = A_main - A
```

Use the current scaled hold, including `F_U + M` in `K`, in `A`
for `f_bavail` and the ordinary block grant. Check the actual unit
grant and data placement as well.
Holding a count of blocks
cannot certify any particular file's path or run. `f_bfree` remains
the installed block count. Fixed-state examples below compare the
same uncharged stock, before any foreground-triggered service.

The [rig](../../userland/bbench/RIG.md) uses the whole 8 GiB raw disk.
The [formatter](../../tools/breenfs/src/bin/breenfs-mkfs.rs) gives
2,097,152 blocks and `G = 10,485` blocks (40.957 MiB), so `K0 = 2,621`.
The saved generation-1 rig input stamped `57faeef55` had one FREE
run, `B = 1,944,106` and `U = 486,026`, one writable FS root at level
1, 79 SPACE nodes at level 1, and no DEAD or PENDING items. The
read-only census and artifact path are in
`~/Library/Caches/fastr-rollout/2026-12-03/d10/bench-geometry.txt`.

- At that pristine cut with no grants, main reports 1,933,621 available
  blocks and this proposal reports 1,933,620. The added threshold is
  one 4 KiB block. The existing 40.957 MiB block hold is counted once.
  Within a single contiguous run with no other charges, the allowance
  can fall by 0, 1 or 2 blocks depending on the remainder mod 4.
- With fragmentation and both base holds, the scalar difference is
  `min(A_main, max(0,(b-4u)-(G-4K0)))`. At `u <= K0` ordinary admission
  can stop with the whole remaining `A_main` visible to main, for
  example at `b=20,970, u=2,621` (an 81.914 MiB FREE fixture in this
  rig geometry), main advertises 10,485 blocks and the proposal
  advertises `A=0`. There is no 40.957 MiB bound on the fragmentation
  penalty. Remaining blocks in short holes do not supply the hold.
  This is a calculated pressure example, not an observed bench cut.
- Under the fixed eight-root price and the same FREE counters as the
  pristine cut, `H_B=11,441` and `K=2,862` give
  `f_bavail = min(1,944,106-11,441, 4*(486,026-2,862)) = 1,932,656`
  blocks, a decrease of 964 blocks from the base-hold example.
- A certified restoring release can borrow below the ordinary hold
  subject to the per-step check. A stock-consuming ordinary release
  preserves the scaled hold. Fragmentation can make it bind with much
  more raw FREE. The line-762 cutoff is a refusal before a 28-block actual
  debit, with a 348-block main estimate.

| Entry point | Change in results |
| --- | --- |
| Create/open-create, mknod, mkdir, symlink, link, chmod/chown/explicit times, setxattr including replacement, non-overwrite rename and named-root rename | Continue through their ordinary admission paths. ENOSPC can occur at the lower availability or when a would-be post-image cannot fund existing debt. Existing link, inode, cookie and collision limits retain their errors. Same-inode rename and other no-ops take no reserve. |
| Write, pwrite, append, synchronous write, truncate-extend, mapped file writeback | Same ordinary boundary. An unaffordable part of a large write preserves the existing short-write/error rule. A mapped writeback refusal can be observed by a sync that stages mapped dirty pages, including `msync(MS_SYNC)`, `fsync` and `syncfs` where they stage those pages. Dirty pages already accepted to a filesystem generation keep their grant. |
| Mutation that invalidates a funded snapshot-deletion witness | Reprice the recursive floor from the settled candidate. Refuse before visibility if the ordered retry cannot certify the per-step check and fund the resulting hold or an allowed continuation. |
| Last-link unlink, non-last unlink, rmdir, overwrite rename, truncate-shrink (including an existing file opened with `O_TRUNC`), remove-xattr and delete-root/snapshot | DEV-225(4f) widens DEV-222(3) to these releases. Return ENOSPC before visibility when neither the candidate nor the ordered exact attempt satisfies the hold or funds a restoring continuation and existing debt while preserving the successor floor. The protected root-deletion route alone can cross that floor. This includes metadata-only and shared releases. Keep the old name, link count and open contents on refusal. Keep main's gross block gate per caller, including main's `Allocate` block gate for overwrite rename (asked for as `Operation::Rename`, review answer above), and the zeroed partial-block requirement on shrink. |
| Ordinary allocation on fragmented FREE | Specified ENOSPC when the usable four-block runs bind even with a positive raw main allowance. For example, `b=20,970,u=2,621` on the rig gives main 10,485 available blocks and D10 `f_bavail=0`. Short holes cannot fund COW. |
| Snapshot, writable clone, empty root creation and operations preparing or switching writable staging roots | Price the scaled hold with the proposed ROOT and its debt. Snapshot or clone creation returns ENOSPC only if that hold cannot be funded after creation. Return EAGAIN if the new root exceeds the pricing limit or certification runs out of work before deciding. The pricing limit applies only to snapshot or clone creation. Empty-root creation has no inherited cleanup debt. A claim-only switch, attach or detach leaves the floor unchanged and needs no new grant. Apply the same post-image rule to any staging change that publishes ROOT or queued data. |
| Internal services, checkpoint, fsync of admitted state, mount and checker | An unfunded optional touch or housekeeping request defers. Maintenance defers when it fails the per-step stock check. A certified below-floor schedule can support writable handoff. Normal publication, final-close service and recovery of a certified state have no space-error or space-latch path. Main's orphan/trim/settlement ENOSPC-to-EIO path moves to pre-visibility admission or legacy mount rejection. For legacy input, writable mount may newly return EIO for a failed certificate, or can now succeed if bounded cleanup works where main's monolithic transaction failed. Full checker reports RS1 for an uncertified schedule. Kernel writable recovery reports EIO at the pre-write recovery-space stage. Actual media/checksum EIO, existing I/O latch behavior, transient ENOMEM/retry and read-only enforcement keep their meanings. Certificate preparation adds fallible memory and metadata reads, which may report ENOMEM or the underlying read error before admitting the triggering operation. |

The error split is an explicit policy change. POSIX `unlink()` preserves
open-file contents and lists no ENOSPC for unlink. The general error
rules permit additional errors where the function does not disallow
them. `rename()` lists an ENOSPC case for the destination entry, and
`write()` specifies its partial-write rule. D10 preserves the old name,
link count and open contents on a refusal. A read's optional time
update does not turn into an allocation error. [POSIX unlink](https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html)
[POSIX rename](https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html)
[POSIX write](https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html)
[POSIX general error rules](https://pubs.opengroup.org/onlinepubs/9799919799/functions/V2_chap02.html)
[Current VFS and reserve calls](../../kernel/src/fs/breenfs/vfs.rs)
[Current ledger](../../kernel/src/fs/breenfs/reserve.rs)

## Create, write and unlink forecasts

Use the existing D7 ARM64 pair as the scale, not a measurement of
D10. Its Breenix small-files reference is 25.688 µs for
create-open plus 128-byte write and close, 16.750 µs per unlink, and
1,753.232 µs per explicit fsync. Its foreground attribution reports
5.5913 µs for create-open admission and 0.9791 µs for write admission
in the instrumented run. [Paired reference](phase3-d7-create-unlink.md#rig-reference)
[Attribution](phase3-d7-create-unlink.md#foreground-time-per-operation)

| Operation | Disk and foreground cost forecast |
| --- | --- |
| Create | Same child/parent, dir entry and index edits as main. On the cached rig's level-1 private-to-one-root geometry, with no paid work or sharing, main's clean estimate is 11 FS nodes, 69 logical SPACE changes, and `min(69*2, 2*79+1) = 138` SPACE nodes, or 596 reserved blocks. These are grant inputs, not written blocks. The unconstrained guard combines the block and unit checks, including the successor floor, with no extra node read, write or flush. At this fixed stock shape, the ordinary capacity loss for the same request is one block. |
| First 128-byte write | One new data block. The main empty-file path with those same geometry inputs and no prepaid SPACE allowance estimates `1 + 4*(6*1+9) + 4 + 4*(2*79+1) = 701` blocks. On a coalescing one-run workload the preserving placement should find the existing choice, adding a unit-loss calculation and comparison per allocation run, with no additional data block or flush. The pressure path can scan candidate runs and shorten a write part. The bound on a physical data REF is 256 blocks, so a contiguous 1 GiB write needs at least 1,024 data allocation runs before splits or rewriting; count placement checks by actual runs. |
| Last unlink | A closed one-page file needs the same namespace edits and release of one payload REF as main. For the level-1 scenario, if main counts two uncopied nodes per parent, victim and orphan path, its estimate is `4*(5*12+6+159) = 900` blocks. The line-762 estimate of 348 is for its different SPACE tree. A candidate can fold the slice and final packet into the current generation after testing the total cost. The same-checkpoint forecast is 0 additional publications per victim. This path adds a post-image check over a bounded prepared victim and SPACE settlement. A pin moves that cleanup out of the foreground generation. A large 1,800-extent victim needs 113 data slices at 16 items per service transaction, plus a final packet, before any smaller retries, promotions, fence checkpoints or batching with ordinary work. A slice allocates no data. |
| Pressure, sharing or a certificate miss | Count private certificate work and bounded retries under the admission ceilings. A cold read, an ordered drain or a blocking pin adds elapsed time. Keep evaluation outside exclusion. |

The per-step gate adds constant work after settlement. Check the
two starting counters against their floor. At or above the floor,
compare the successor counters against the successor floor. Below
the floor, compare both stock and floor pairs against the starting
cut, for at most six comparisons including the starting check.
Checking admission against the scaled hold adds two comparisons.
The counter gate adds 0 item actions, 0 node fetches, 0 allocations
and 0 I/O requests per step.
Repricing on a dependency miss still pays the bounded preparation
and route work above. No walk occurs in the counter gate itself.

Budget 12 ns for the combined stock guard, including the floor
comparisons, using DEV-220(1)'s S2 heap-allocation result as a design
proxy. Charge one combined guard per settled candidate and one
placement guard for the first write. At the rig ceiling of 2,621
candidate attempts, the stock guards add at most 31.452 µs at that
proxy rate. The 21.06 ms warm and 2.12 s cold ceiling estimates
below include that cost at their stated precision. Measure the
guard and these rows in the D10 build pair. A miss follows
DEV-123(4), with same-head re-attribution before the lane's next
item.

The table forecasts warm foreground time using D7 as the baseline.
For added evaluation work assume 0.25 µs per logical item action and
0.50 µs per warm metadata-node fetch. Use 100 µs per cold fetch in
place of the warm rate where I/O is required. These are planning
rates. The no-debt unlink budgets a private check of 16 actions and
four fetches for the victim and settlement. The one-pinned-orphan
column assumes an unrelated empty regular victim with a two-level
FS and SPACE tree and a certificate miss. Budget the orphan's final
packet plus changed placement and SPACE closure, adding 24 actions
and eight warm fetches (10 µs) to each call. A verified suffix
instead uses its dependency probes at the same rates. With a DEAD
backlog and a miss that needs to reprice one DEAD and promotion
prefix before joining a checked suffix, budget 64 actions and 16
fetches (+24 µs) per call in addition to the no-debt column. This
scenario assumes a sparse warmed prefix. A densely shared step or
a deeper invalidated suffix pays its measured action and fetch
counts up to the admission caps. At the rig caps those rate inputs
give 21.06 ms warm or 2.12 s cold at the budget ceiling, including
the counter gates and before
any drain, pin or scheduling wait. Those figures describe cases
that can refuse on the cap as well as funded paths.

| Operation | Debt-free forecast | One pinned orphan, bounded reprice | DEAD backlog, prefix reprice |
| --- | ---: | ---: | ---: |
| Create-open admission | 5.6033 µs | 15.6033 µs | 29.6033 µs |
| First 128-byte write admission and added placement | 1.0031 µs | 11.0031 µs | 25.0031 µs |
| Create-open, first write and close | 25.724 µs/file | 45.724 µs/file | 73.724 µs/file |
| Closed last unlink | 22.762 µs/file | 32.762 µs/file | 46.762 µs/file |

These models assume the pinned victim remains open and that no
additional checkpoint is needed in the foreground call. At D7's
fsync price one additional publication per 100 files adds
17.53 µs/file. The build records action/fetch counts, allocator
requests, publications and waits so the pair can distinguish
guard cost, evaluation and blocking.

## Check-first oracles and PR split

Author each named check in its own commit and record its red result on
main or on code with the relevant behavior still identical to main.
The red expectations below come from the stored probes or the stated
main branch. The Python checks in this PR exercise fixed arithmetic
from the design. The checks below belong to the implementation.
Use the production allocator, B-tree, publication and recovery in the
host adapter. Use a recording device for write cuts and persist the
same outcome that the selected superblock sees.

| Slice | Red behavior in main | Required deterministic check |
| --- | --- | --- |
| 1. Per-step stock check (DEV-227(1a–c)) | In line 783's fixed settled trace, the existing gross funding gate allows a fourteenth reap with 554 units, because the step can allocate 159. Its installed successor has 395 units, below the 477-unit floor. | First commit a host regression at the production decision boundary with fixed settled receipts, including sufficient gross blocks. Accept the first thirteen reaps and defer the fourteenth at 554 without publishing or losing its DEAD item. The floor assertion is red under main's admission. With a single staged named root at the same price, attach and detach it and require the same refusal before and after detach. Use a companion successor whose SPACE level or node count raises the floor to distinguish repricing from reusing the old witness price. Exercise route priority and installed promotion credit before retrying the deferred step. |
| 2. Bounded service and completion evaluator, exercised on host first | One 1,800-extent ORPHAN fails at 1,024 units before its first commit. Main mounts a detached writable TRIM-only cut with the marker still present. | Run a large ORPHAN and a linked TRIM through the new service at fixed geometry, including a detached writable root. Check key counts, `nblocks`, surviving contents, full checker invariants, shape-exact settlement receipts including self-generated SPACE work, and the reserve budget through each cut. Capture a split/retirement and a promotion whose grant must come from starting FREE. Inject cuts before metadata flush, during slot publication and before install, and reopen the selected state. Add a pinned-reader cut that prevents the chosen promotion until its bound advances. This case is red on main's first-write failure or undrained TRIM, not on the absence of instrumentation. |
| 3a. Durable repricing and admission, with slice 3b in the same production change | The shared-orphan probe creates a read-only snapshot and leaves three more live FS nodes after cleanup without funding them at creation. Writable clone creation can copy markers without admission for either copy. | Give the pinned victim exactly the certified unshared budget. Snapshot and clone attempts that raise the demand beyond stock fail before ROOT and refcount visibility. Require the unsafe main post-snapshot crash cut to fail writable recovery. A funded-slack control succeeds. Check both the old retained paths and the clone's extra debt, then delete the sharing root and check credit only after DEAD and eligible PENDING. |
| 3b. Ordinary hold, release floor and legacy classification | Line 762 succeeds and installs `(4068,0)`; both zero-unit legacy cuts pass the full check. Main's ordinary scalar grant can still succeed at `u=K` if raw blocks exceed the byte hold. | Reject the unsafe pinned unlink before any changed name/FS state. Use a funded pinned release with a certified restoring continuation as the success control. Include the 128-unit control or report the measured cost that makes that geometry fail the new policy. Check ordinary write and create against fixed short-run fragmentation at `u=K`, with positive main availability, and require D10 ENOSPC and `f_bavail=0`; use a sibling state with enough units for success. Require explicit writable-space checker rejection and no device writes on writable mount for both saved zero-unit cuts, with read-only namespace/data intact. |
| 4. D8 live custody and activation gate | The block-only main ledger admits the competing allocator in the fixed unit-pressure case. Main's mount cannot retire the mixed maximum debt cut that needs more than its one-transaction reclaim can fund. | Drive the real ordered exact/deferred paths with a mixed last-link/TRIM workload at the certified cap, both pinned and detached cases, plus a competing data run that would break the held units. Crash after an acknowledged checkpoint, reopen and retire the funded work. One more request must exercise ordered exact success (closed victim), deferred fallback, and exact ENOSPC (pinned victim) in separate fixed states. Assert the earlier promises survive and that final close transfers the runnable charge once. The mixed test must also run with exact producers against main to show the recovery failure independently of D8's feature flag. |

Capture the red results for these host cases in the implementation's
check-first commits.

- **1/2, below-floor install and writable handoff (DEV-229(1)).**
  At the production per-step decision, start at 200 installed units
  with a 477-unit deletion floor and sufficient gross blocks. Use
  settled receipts for a stock-neutral T−2 fence and successive
  promotions from 200 to 350 to 477, with non-decreasing blocks and
  unchanged floor. Charge each promotion's peak to its own starting
  FREE runs. After each selected cut, rebuild the certificate and
  require the funded schedule to reach the floor. From the same
  starting stock, reject a 159-unit reap even if its own grant fits.
  Independently reject a successor that raises the floor, and one
  whose grant fits only by counting its own promotion credit. Check
  refusal before writes and retain the queued work. Main's gross
  gate lacks the installed-stock check. For a production recovery
  red, take the saved line-762 zero-unit image, remove one copy of
  the selected slot in the host recorder, and require EIO before
  any write. Main repairs the slot before failing orphan cleanup.
  Explicit read-only recovery must still select the surviving copy.
  The round-5 host probe on main's code selected it read-only, then
  recorded nine write or flush events before writable EIO.
- **3a/3b, recursive hold and cleanup at full ordinary capacity
  (DEV-229(2), DEV-230(1)).** In the check-first commit use
  the fixed settled receipts at the production admission and service
  decision boundaries. Starting with seven named roots, require the
  eighth snapshot or clone to return ENOSPC with 2,861 candidate units
  before ROOT or REF publication, and to succeed with 2,862. Use
  20,970 uncharged blocks and no outstanding grants. With eight
  roots installed, assert `f_bavail=0` and refuse an ordinary
  four-block, one-unit grant. These assertions are red on main:
  the scalar ledger reports 10,485 available blocks and grants the
  ordinary request. The creation check also distinguishes main's
  gross-block admission from the unit hold.

  Without deleting a snapshot, run the 159-unit descendant reap,
  any required T−2 fence, and the funded promotion from the
  [eight-root fixture](#cleanup-when-ordinary-allocation-is-full).
  Check the installed counters at each cut, the funded deletion
  floors, the unchanged ROOT set and `f_bavail=4` after promotion.
  Success of the reap alone is also possible on main. In a separate
  sequence, reject a deletion route that starts at the single-route
  peak and leaves only 159 units for the next root. Verify successive
  funded deletions and recompute the hold on each creation and
  deletion. Include a ninth-root success at 3,180 units to exercise
  continued scaling.

- **3b, shared release under pressure.** Run one VFS sequence on main
  and on D10 from one fixed start. Main strands a
  deletion on units, not gross blocks, so the start fragments FREE into
  three-block runs plus `h` four-block runs. It also holds a read-only
  snapshot that shares the live root. Fix `G` so that `K` covers the
  witnessed deletion route at this geometry, and set `u = K + h`, where `h` is
  below one shared unlink's unit debit. Unlink the shared file through
  VFS and commit. Then call normal VFS snapshot deletion and assert that
  ROOT removal, its REF drop and SPACE settlement publish, with gross
  FREE still above main's deletion grant at the call. On D10, the
  unlink is refused before visibility with its name and link count
  kept. Deletion then publishes, the retried unlink releases the
  now-unshared paths, the first productive promotion credits only
  eligible installed releases, and an ordinary write uses the
  recovered stock. Check the selected crash cuts. The decisive
  assertion is the deletion, so main's red comes from its settlement and
  not from the D10 refusal. A saved host probe on main's code ran this
  shape with `G=32` (K=8), 4,096 FREE blocks and `u=13`. The unlink
  published at `(4048,1)`, and deletion then returned ENOSPC at
  `prepare-reap` with 4,048 gross blocks. From `u=12` the
  same sequence stranded at `(4048,0)`. From `u=5` to `11` main
  accepted the unlink and then failed its publication at
  `prepare-reap`. That probe's `G=32` is below the format section 2.8
  floor, so it shows only main's mechanism. The implementation PR uses
  a `G` that conforms to section 2.8 and passes `breenfs-check --full`,
  fixes `h` from the D10 route price, and records the red run in its
  check-first commit.
- **3a/3b, foreground work with pending cleanup.** Run create, a one-block
  write and closed-file unlink against otherwise comparable cuts with no
  debt, one pinned orphan, and a small versus large DEAD backlog. Keep
  the edited paths and their grants comparable. Count foreground debt
  visits, SPACE edits and metadata reads, including retries. Exercise a
  funded success and a fragmented cut in which main's scalar grant allows
  admission at the held-unit boundary. Require bounded foreground work
  and writable recovery of the resulting cuts. The stock
  assertion provides the main red case. The work-count assertions guard
  against rebuilding the full certificate on each operation once D10 exists.
- **2, mount with pending snapshot reaping.** Crash after a published
  reaper step with a fixed large descendant backlog and no ORPHAN or
  TRIM. Record peak live certificate bytes, node reads and work through
  the point at which the mount may admit ordinary writes. Use two
  backlog sizes, including the 4,096-node cut, with the same per-step
  limit. Verify that both cuts satisfy the byte, fetch, item and step
  bounds and reach durable cleanup or validated handoff. Assert that
  the handoff is at or above the recursive floor or has the certified
  rebuilding schedule in case 1/2. Without the required certificate,
  require recovery-space EIO with read-only access.
  Main returns from DEAD-only recovery
  with the backlog still outstanding and without qualifying that
  handoff. Check the first write cut with the recording device and
  verify that read-only access still works.

Slice 1 lands the per-step decision and its host oracle behind the
production gate. Slice 2 adds bounded preparation, handoff evaluation and
host validation. Slice 3 switches checker, mount, production admission
and the service together. Update format documentation
sections 2.8 (the block/unit hold and release grants), 3 (the writable
admissibility invariant RS1) and 5 (the full checker finding and exit
4). Switch writable recovery only when the affected producers enforce
the same contract. Slice 4 applies the certificate to deferred custody
and makes `RECOVERY_SPACE_CONTRACT` eligible to turn true under the D8
gate. Turn on D8 deferred admission only after the separate coordinator
activation ruling. Keep #3511 open until the production checker and
mount verdicts land.

### Slice 1 implementation

The BreenFS reservation ledger accepts a settled step through its certified
admission gate. The step carries a priced cut on each side of settlement
and the peak funded from starting FREE. The gate checks both stock dimensions,
uses the successor's own floor, and gives a certified deletion suffix priority.
The same decision can check a step with a grant already in custody. Slice 2
supplies the prepared service receipts and writable handoff evaluation. Slice 3
supplies durable repricing and switches admission, the service, mount and checker
together. The existing scalar production callers retain their policy until that
switch. The scaled hold, `f_bavail` and the DEV-231(2) root-count cap belong to that
switch, including the at-cap SPACE-growing write.

DEV-39(2) fixture detail. The line-783 test injects the stock receipts at the
reservation boundary and uses the production allocator, reaper and recorder for
DEAD ownership and write cuts, since the trace gives an arithmetic counterexample
and has no demonstrated disk geometry. The below-floor cases supply the certified
suffix at the same boundary; reconstruction from the selected cut is in slice 2.

### Slice 2 implementation

The host adapter evaluates the selected checkpoint through the BreenFS
transaction editor and encodes each proposed successor with the existing
publication code. The evaluator retains a private overlay and compact
receipts. Replay prepares each receipt against its installed predecessor,
checks the allocation placement and SPACE settlement, and writes through
the existing metadata and slot barriers. A live reader pin can park a
receipt before the promotion writes. The receipt names the released
generation it needs. The retention of a prepared optional reap at
handoff is a work and funding check for one node. The live writer can
defer that reap and recheck it at its actual installed cut.

The settled ledger checks the supplied installed generation and the
gross FREE count less outstanding charges before reserving a candidate.
Only one settled candidate holds a grant at a time. The protected
deletion receipt names its ROOT ID. Funded ordinary work can install
above the floor while that route is active. Only the route owner may
use the protected suffix.

DEV-39(2) scheduling detail. Under half the base cleanup unit budget,
the evaluator considers a productive promotion before the next inode
slice so that it can still pay the promotion's SPACE COW from starting
FREE. The post-step floor check still applies to each candidate.

DEV-39(2) fixture detail. The staged-root companion derives its
fixed-envelope price from the actual installed SPACE geometry, whose
level and node count differ from the synthetic line-783 trace; attach
and detach exercise the same durable named ROOT. The block-only
companion passes on slice 1 because its two-dimensional comparison
already handles this case.

DEV-39(2) checker detail. The host fixture requires the full checker to
reject any invariant finding and allows the checker's
warnings-only exit for underfull nodes and crash-slot census warnings,
since the shrinking editor deliberately preserves underfull siblings
and the crash cuts can have a single durable slot.

The kernel mount, checker verdict and production callers still use their
existing interfaces. The fixture supplies the recursive floor at each
settled geometry. Slice 3 owns the durable appraisal and activation.


### Slice 3 pre-wiring checks

The streaming census charges a 512 KiB workspace for the decoded path
and transient read buffers. A cold fetch still counts against the
fetch meter. Decodings retained in a trial's transaction cache are
charged 64 KiB each for the lifetime of the trial. The FREE, DEAD and
PENDING indices have their own charges. A restart bound charges at most
`858N+P` actions and `5N+1` fetches for a SPACE tree of `N` nodes and `P`
PENDING items. Each node holds at most 778 leaf items and each of four
typed walks spends at most 20 routing actions per node. The walks have
disjoint item ranges except that they visit PENDING twice. The fifth walk
counts topology. Restart also charges up to 24 fetches and 480 actions
per already-scanned root. With an empty suffix, no earlier roots and no
PENDING items, the restart check covers up to 4,888 nodes by item actions
and 104,857 nodes by fetches. The actual suffix, PENDING count and 32 MiB
workspace reduce what the evaluator can certify. Initial handoff with no intermediate checkpoint uses the
metered work of the actual scan.

DEV-39(2) custody detail. The reservation ledger owns the identity of
an active deletion route across grants. A settled receipt describes
the step; the ledger supplies the owner and recomputes the stock net of
competing claims. A scalar grant without a physical placement can
cost one usable unit per granted block, so the pre-wiring ledger uses
that bound. The installed-tree check derives REF, DEAD and PENDING
deltas, net SPACE topology change and FS item changes from both cuts.
The PENDING receipt counts changed installed keys.

#### Exact repricing at a SPACE split

A host fixture with one named root sharing the default tree starts at
SPACE level 1 with 442 nodes and FREE of 1,639,118 blocks and 409,779
units. One 4 KiB write in a sparse hole installs at SPACE level 2,
leaving 1,637,313 blocks and 409,328 units. That write COWs the shared
root; deleting the named root then creates one DEAD parent with 441
outgoing references. The actual settled reap uses 88,820 item actions
and 13,345 fetches after the allocator census, and allocates 1,780
blocks. The v1 checker reports only underfull-node warnings both before
the write and after the published root deletion. The host reproducer
and logs are in `~/Library/Caches/fastr-rollout/2026-12-03/d10pr3/`.

Deleting the named root directly from the shared input leaves no
DEAD parent and stays at SPACE level 1. The ordinary write changes
both facts with the same root count.

The measured reap exceeds the 41,936 actions available to the
entire foreground reprice on this volume. It does so at one named
root, even before adding a delete, fence, promotion, or ordered retry
to the charge. Pricing only the current shared REF is insufficient
because the unchanged root count can become an exclusive drop after
an ordinary write. A positive root-count cap with the existing exact
cold trial therefore needs a different pricing method or certificate
renewal outside foreground admission. The wiring needs a decision on
that boundary under DEV-39(2); the test above supplies a reachable
post-write input to check the decision. <!-- claim-lint:ok: shared-space-growth.log and shared-space-control-deletion.log contain the host replay counts and the no-write deletion control. -->

#### DEV-236 maximum-geometry stock

Hold one constant stock share for each durable named ROOT other than ID 1.
The hold changes with ROOT count. Under the existing grant exclusion, the
foreground recovery-space guard uses only that count and the block, unit
and debt counters.

- A v1 node uses four 4 KiB blocks. The 8 GiB disk can accommodate a SPACE
  root at level 7, the format maximum. Even requiring two children at the
  root, the minimum-height construction uses `1 + 2*7 = 15` SPACE nodes.
  Internal nodes can have one child below the root, and low occupancy is a
  checker warning. The volume therefore gives no lower maximum height.
- An internal DEAD parent can name
  `floor((16,384-48)/37) = 441` children. It and its 441 children need
  `442*4 = 1,768` blocks. A leaf can name at most
  `floor((16,384-48)/(21+24)) = 363` extents. The route therefore budgets
  `ceil(441/16) = 28` reap steps, with retirement of the parent in the
  last step. The approved 30-step stock envelope includes the
  ROOT/REF settlement and retains the original promotion share.
  DEV-238 moves promotion to ordinary service. Descendant DEAD work
  and PENDING promotion are governed by the ordinary per-step floor.
- Use the hard preparation limit through settlement at level 7, charging
  COW, rebalances, splits, retired allocations and generated SPACE
  edits. The bounded service charges 96 KiB per node allocation against a
  32 MiB trial limit with 512 KiB of fixed scratch. With the same limit on
  the live service, `S = min(floor(G/4), floor((32*1024-512)/96))` caps each
  accepted step before credit. Other charges can only lower the number of
  allocations that fit. `S = 336` units and `4S = 1,344` blocks on this disk.
  For scale, the legacy path multiplier alone prices a reap slice with
  `2*16+2 = 34` external edits at `34*(7+1) = 272` units. Across 28 slices
  that estimate is 7,616 units before the ROOT step, promotion or margin.
  It is a grant comparison and does not certify actual settled debits.

[V1 node and volume format](../fs/breenfs-format.md#22-nodes-and-keys)
[Checker occupancy](../../tools/breenfs/src/check/walk.rs#L295)
[Service meter](../../kernel/src/fs/breenfs/recovery_service.rs#L21)
[Allocation charges](../../kernel/src/fs/breenfs/txn.rs#L849)

The approved per-root stock envelope is `R = (2+ceil(441/16))*S`, or
**10,080 units and 40,320 blocks**. Charge the maximum cleanup step as
`S`, giving `K(N) = max(floor(G/4), N*R+S)` units and
`H_B(N) = max(G, 4*(N*R+S))` blocks. Use checked arithmetic. The
rig cap is `floor((floor(V/4)-S)/R) = 51` named roots for
`V = 2,097,152` blocks. The cap counts snapshots and clones together and
excludes the default ROOT. Attempting to create a 52nd snapshot or clone
returns EAGAIN. Within the cap, the candidate's charged FREE and the gross
gate can cause ENOSPC. The recorded pristine FREE could cover at most 48 named
roots before any creation debits. Ordinary writes use the constant floor,
including through a SPACE split.

| Named roots | K (units) | Block hold | Hold as share of volume | `f_bavail` on the recorded pristine stock |
| ---: | ---: | ---: | ---: | ---: |
| 0 | 2,621 | 10,485 | 0.5000% | 1,933,620 |
| 1 | 10,416 | 41,664 | 1.9867% | 1,902,440 |

The availability comparison uses the same starting stock in both rows,
`B=1,944,106`, `U=486,026`, before any root creation debit. The calculation
is `min(max(0, B-H_B), 4*max(0, U-K))`. DEV-237 accepts the
10,416-unit hold for one named root, 41,664 blocks or 1.99% of
the rig volume. Subsequent named roots increase the hold by 10,080
units (39.375 MiB).

Before each protected install, compare the exact starting stock, peak and
installed receipt with the step's share and the floor for the remaining
route and other roots. Log a share overrun with the ROOT, generation, work
kind, share and actual peak. Defer that step before publication, preserving
its queued work. The arithmetic funds the specified number of accepted
steps. Completion still requires evidence that a full 16-edge slice fits the
meters at maximum geometry, that the existing gross delete grant fits at
the floor, and that partial DEAD progress survives a crash. The saved
SPACE-growth replay is the input for the check-first case. Assert the 4 KiB write
publishes at level 2, then require deletion to complete with at most 16
outgoing references per step and a clean full-checker result apart from
the fixture's occupancy warnings.

#### DEV-238 deletion completion

A shared-root deletion can have no productive promotion. A valid 8 GiB
v1 fixture has a default root and a snapshot sharing one FS leaf, one
SPACE leaf, and no PENDING or DEAD work. ROOT removal drops the FS REF
from two to one, then replaces the SPACE leaf. The only pending run
is the old SPACE leaf's four blocks. Once that run is eligible, the
promotion needs a new SPACE leaf. It credits four FREE blocks and
allocates four FREE blocks, quarantining the prior leaf. Repeating the
fence and promotion produces the same stock. The hold for the removed
root, meanwhile, is no longer needed.

The host replay installed ROOT removal with FREE falling from
`(2,097,120 blocks, 524,280 units)` to `(2,097,116 blocks, 524,279 units)`.
The evaluator declined the only eligible promotion when asked to restore
one more unit. Three installed control promotions each preserved both
FREE counters. The full checker accepted the start and end cuts
with exit status 0. Evidence is in `d10pr3/shared-root-promotion.log` and the
companion full-checker logs.

DEV-238 sets the completion boundary at durable ROOT/REF removal when
no dropped DEAD parent remains and installed stock funds the remaining
roots' floor. Return the removed ROOT's hold at that cut, regardless of
the change in installed FREE. The shared root in this fixture returns its
hold while the live root keeps the same FS leaf. The SPACE PENDING run
and any uniquely owned space re-enter FREE through ordinary promotion
under the per-step floor and reuse rules. In the line-819 case the first
441-reference reap takes 28 service steps of at most 16 references each.

#### Standard acceptance volume

The ARM64 filesystem suite's snapshot and clone cases select an empty v1
scratch volume with 16,384 blocks of 4 KiB. They require the first named
root to be admitted. The standard formatter produced 16,352 FREE blocks
and a 4,096-block global reserve. The DEV-236 formula gives
`S = min(1024, 336) = 336` units and `R = 30*S = 10,080` units.
The first root requires `K = R+S = 10,416` units, or 41,664 blocks.
Dividing the raw volume by four gives an upper bound of 4,096 units.
Its volume cap is `0`, so the first snapshot or clone hits the cap before
candidate debits. Reducing the route by the former promotion share
would still require 10,080 units including the cleanup margin.

The existing VFS reproduction of `delete-returns-space` passed on
the main-equivalent path, returning 1,028 blocks against a 1,024-block
requirement. Applying just the stock cap temporarily at
`snapshot_request` made the same check fail at `SNAPSHOT_CREATE`
with EAGAIN. The probe was removed after the check. The logs are in
`d10pr3/dev238-standard-scratch-{stock,main-vfs,cap-vfs}.log`.
A volume-specific price that admits snapshots on this geometry needs
a new bound for the maximum route and cleanup step. The standard
acceptance case continues to require the 64 MiB volume.
[Scratch formatter](../../scripts/breenfs-suite-fixtures.sh)
[Snapshot and clone cases](../../userspace/programs/src/filesystem_snapshots.rs)
[Existing VFS reproduction](../../tools/vfs-host-tests/tests/snapshot_case_setup.rs)

#### DEV-239 volume geometry and SPACE settlement

V1 reserves 24 blocks for the prefix and slot rings. With one live
FS root, `floor((V-24)/4)-1` bounds the number of SPACE nodes for a
`V`-block image. The bound counts the entire partition available to
nodes. Simultaneously holding FS descendants, file data or FREE takes
blocks out of that bound. A level-7 tree needs as few as 15 nodes with
two root children and one child per non-root internal node. A parent
with 441 distinct children needs 442 nodes. Sparse nodes are valid
under v1, so both volumes can carry level 7 and 441 outgoing edges
in the same image. The 64 MiB level-7 witness has 1,584 SPACE nodes,
441 children under its named FS root and 7,811 FREE blocks.

| Volume | SPACE node ceiling | Max level / DEAD fan-out | Trial allocation ceiling `S` (units) | Fixed equal-share `R` / one-root `K` (units) | Volume cap under that envelope |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 16,384 blocks | 4,089 | 7 / 441 | 336 | 10,080 / 10,416 | 0 |
| 2,097,152 blocks | 524,281 | 7 / 441 | 336 | 10,080 / 10,416 | 51 |

The trial ceiling is `min(floor(G/4), floor((32 MiB - 512 KiB)/96 KiB))`
in both rows. It caps allocations in an accepted trial. Each route
also needs to finish its required steps under that ceiling.
The 8 GiB values retain DEV-237's approved stock and cap. The 64 MiB
row records the rejected equal-share result from the same calculation.
A usable per-root bound and cap for 64 MiB remain open in
[#3530](https://github.com/ryanbreen/breenix/issues/3530).

Exact foreground pricing with the current engine also fails at 64 MiB.
On a level-2 SPACE image with 446 SPACE nodes and a 441-edge named
parent, ROOT removal installed at generation 3 with 12,331 FREE
blocks. Preparing the first reap used 67,157 item actions and 10,559
fetches after the allocator census. The 64 MiB foreground limits are
16,384 actions and 8,320 fetches at `G=4,096`. This witness defeats
the block-count argument for repricing even one root by that path.

The capped service has a separate liveness defect at both sizes.
The SPACE feedback witness has 2,100 leaves and six internal nodes.
The leaf containing ROOT and FREE is at address `A0`. Each leaf at
`A(i+1)` contains the REF for the leaf at `Ai`. The ROOT edit
copies `A0` and queues its REF removal. Settlement of that removal
then copies the next leaf and queues its REF removal. The delayed
REF heads repeat that pattern through SPACE closure. The tests start
at generation 2 with one named FS leaf and no DEAD or PENDING.
Both images pass the full checker with occupancy warnings.

- At 8 GiB, the cut has 522,174 FREE units. The atomic ROOT/REF
  trial refuses at 336 units. With that cap lifted, it settles
  after allocating 8,424 blocks (2,106 units) and using 129,256 item
  actions and 26,693 fetches. A trial that disables sibling
  rebalancing in recovery still allocates 2,106 units.
- At 64 MiB, the same layout has 1,982 FREE units. The same atomic
  step exhausts FREE even with the trial limit raised to 4,096
  units. Disabling sibling rebalancing still exhausts FREE.

Both trials are private and leave generation 2 selected. Splitting
the dropped parent's outgoing edges cannot address work that occurs
during ROOT/REF removal. With the current SPACE closure, treating the
trial ceiling as a serviceability bound would admit an 8 GiB volume
whose protected deletion cannot progress despite funded stock.
Activation stops at this deterministic check. A possible resolution
is bounded SPACE compaction before the protected publication, with a
writer invariant that preserves the resulting closure bound. It
requires a crash-safe preparation order and must preserve
the bound across ordinary writes. The new
64 MiB host check exercises both creation modes and the whole-unit
availability rule on the suite geometry.

The reproduction is `d10pr3/dev239/reproduce-dev239.sh` under the
December 3 rollout cache. The counter path uses the production
[settlement loop](../../kernel/src/fs/breenfs/txn.rs#L1537) and
[node allocator](../../kernel/src/fs/breenfs/txn.rs#L849).

#### DEV-236 create and unlink forecast

The old unlink forecast charged `16*0.25 + 4*0.50 = 6 µs` to re-run a
private victim/settlement check, then 12 ns for the guard. That adds
6.012 µs per file. Holding named-root stock constant removes the new
foreground trial. For the warmed, no-pressure path use the existing
namespace reservation, and check the proposed grant and resulting debt
against the charged stock before visibility. A last unlink includes its
cleanup debt in that comparison. Keep the original namespace and ORPHAN
edits, and have the existing worker use the already funded cleanup when
it sees the closed victim. The warmed workload writes one extent per
file. Its cleanup can remove the extent, inode and ORPHAN in one bounded
packet in the existing publication. This avoids an intermediate INODE
rewrite, a second ROOT edit and another publication for the same victim.
Directly replaying slice 2's separate extent and final transactions would
add those costs. This forecast assumes the common packet uses the existing
worker's edit pass and adds no preparatory walk or publication.

| Operation | Added work in the warmed forecast | Added time per file |
| --- | --- | ---: |
| Create/open | One combined grant/stock/debt comparison against the fixed hold. No extra node read, edit or flush. | 12 ns |
| First 128-byte write | One grant/stock comparison and one placement comparison for the one data run. | 24 ns |
| Close | Existing pin release. The writer already charged the file's work. | 0 ns |
| Closed last unlink | One combined grant/stock/debt comparison. The existing ORPHAN edits supply the cleanup obligation. | 12 ns |
| Closed victim cleanup | One exact settled-stock check in the worker. Charge the whole check to the unlink row as a conservative timing allowance. | 12 ns |
| Named-root pricing, private trials and new publications in either row | 0 occurrences in the warmed forecast. | 0 ns |

The checks above use counter arithmetic. The 12 ns per check is the
existing design proxy, with no measured instruction cost at this head.
Existing debt includes funded pending work. A stale or unfunded obligation
must use the existing pressure handoff or refuse before visibility.
Do not add per-call scans to resolve it. The forecast has 734.6 ns of
headroom per create iteration and 478.5 ns per unlink against a 3% increase
over D7. At its 1,753.232 µs fsync price, one extra publication per 100
files alone adds 17.53 µs per file and would fail that gate. The paired
work count must verify the common packet and compare actual publications,
allocations and reads before treating these proxy numbers as observed.

| Row | D7 / sequential reference ratio | Revised predicted ratio | Relative rise |
| --- | ---: | ---: | ---: |
| `disk.create` | 6.170× | 6.178× | 0.14% |
| `disk.sequential-write` | 1.610× | 1.610× at reference precision | — |
| `disk.unlink` | 6.321× | 6.330× | 0.14% |

The older headline's 6.412× unlink reference gives about 6.421× with the
same 24 ns allowance. The forecast adds 12 ns per actual sequential data
placement and uses DEV-228(1)'s 0.565 s / 0.351 s reference. For 1,024
runs, placement adds 0.0123 ms. These are reference-based forecasts.
[D7 paired reference](phase3-d7-create-unlink.md#rig-reference)
[Phase 3 headline](phase3-gap-plan-20261201.md#25-s1-fix-4-one-mount-table-read-per-pathname-walk-lane-p-december-3)
[Benchmark workload](../../userland/bbench/src/io_work.rs#L69)
[Existing create and unlink paths](../../kernel/src/fs/breenfs/vfs.rs#L4611)
[Existing orphan reclaim](../../kernel/src/fs/breenfs/ops.rs#L2284)

For later implementation, run the scoped deterministic checks according
to DEV-30, with no effort-suite run. The coordinator can authorize a targeted
ARM64 acceptance or matched pair for the publication and allocator
changes after the host results. Compare create, write and unlink with the same
before/after rig geometry, check pressure thresholds off-box, and record
the certificate's failure counters and on-box evidence. DEV-31, DEV-32,
DEV-100 and DEV-224 apply to any subsequent rig or deploy. This design pass read
saved evidence and a cached disk, without a new bench, boot or R240 action.
