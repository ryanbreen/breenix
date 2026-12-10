# BreenFS v2 notes

Working notes for BreenFS v2 (operator-approved option B, ruling DEV-295): a logical journal, an
authoritative in-memory namespace and a unified page cache. This file holds the decisions,
numbers and deviations as the work goes. The plan itself is written separately.

On main (DEV-299(3a)) the journal is on by default. The front end, the checkpoint's off-lock
replay and cancellation reach main in the carve `fs/breenfs-front-20261207` (DEV-304(4)), with
the front end on by default for writable journalled mounts; the simulator turns it off with
`BREENFS_SIM_FRONT=0`. Notes below that say `BREENFS_SIM_FRONT=1` turns it on describe draft
#3594 before the carve, and the notes on the rig check's build switch
(`BREENIX_BREENFS_JOURNAL=1`) and `BREENFS_SIM_JOURNAL=1` describe the draft before the journal
landed. `profile_rig.py --samples` stays in the draft.

## The simulator (tools/breenfs-sim)

Built first, so each v2 step can be priced and crash-checked on the host before a rig run.
Usage and structure are in `tools/breenfs-sim/README.md`; the gate result is in
`tools/breenfs-sim/calibration.json`.

### Calibration against main 42b5f29d0 (gate result: fail)

Fresh, full scale, median of 5 samples, against the rig's fresh values and Linux's paired median
(hl-buddy-20261206-a):

| Row | Rig | Sim | Error | Sim / Linux |
|---|---|---|---|---|
| create | 14.9 us | 15.38 us | +3.2% | 3.73x |
| stat | 1.56 us | 0.89 us | -42.8% | 1.71x |
| unlink | 14.4 us | 16.30 us | +13.2% | 6.12x |
| fsync | 0.745 ms | 0.561 ms | -24.7% | 1.82x |
| sequential-write | 0.635 s | 0.716 s | +12.8% | 2.12x |
| sequential-read | 69.9 ms | 50.7 ms | -27.4% | 0.95x |
| driver-mmap FS part | 1.55 us | 0.42 us | -73.2% | 1.88x (with the rig's 1.70 us outside) |

| Counter | Rig | Sim |
|---|---|---|
| fsync KiB written per 4 KiB append | about 79 | 76.0 |
| fsync flushes per call | 2 | 2 |
| sequential-write publications | 12 | 12 (through the two-writer assumption) |
| sequential-write flushes | 24 | 24 |
| small-files commits per sample | 21-25 (lane J, 3594568e8) | 0 |
| small-files path-cache invalidations | 70,735 | 70,000 |

The misses and their likely causes are in calibration.json's notes. In short:

- stat and the mmap FS part miss guest-side kernel work the host does not execute (per-lock
  interrupt and preemption bookkeeping, user-pointer checks, mapping-state setup). No
  constant models it, and fitting one to the row would break the one-meaning rule.
- sequential-read runs on the host page-cache stand-in.
- The commit counter misses because the sim's fresh mount does not build the rig's grant
  backlog, so #3588's cascade does not fire (0 commits in each of 21 aging rounds). The create and unlink matches may therefore be
  partly offsetting errors.

Aging over 21 rounds on one mount: no create or unlink growth (-1.7% and -0.6% at round 4).
fsync grows 29% by round 4, about half of the rig's aged +0.32 ms. The rig's create and unlink
growth is therefore outside what the sim models, most likely in the grant backlog and commit
cascade.

Times: `quick` takes 9.3 s after a code-changing one-file edit in kernel/src/fs/breenfs,
including the 5.5 s incremental build. `full` takes 46.2 s: full-scale rows, 21 aging rounds,
1,245 crash workloads with 15,309 images, ENOSPC and 6 fault sites.

### Crash, ENOSPC and fault results at this head

- **Crash:** 15,309 images, 0 failures. The negative control (a device that loses its last
  completed flush) fails 890 of 8,048 images, so the checks can fail.
- **ENOSPC:** the data fill accepts 49.3 MB of the 64 MiB volume and the file fill 10,108
  files. Both end in ENOSPC, keep the acknowledged data, take writes again after unlinks,
  and recover clean.
- **Faults:** 6 of 6 sites pass. Space-allocation refusal latches the mount (drain-dirty
  ENOSPC). Inode-copy and dirty-page refusals return ENOMEM and leave the namespace unchanged.
  Sync-receipt, cold node-read and commit-node refusals complete.

### Spikes

- **D8** (`variants/d8.patch`: `DEFERRED_ADMISSION` and, for the compile-time assertion,
  `RECOVERY_SPACE_CONTRACT` set true). Reduced-scale A/B against main:

  | Row | Main | D8 | Change |
  |---|---|---|---|
  | create | 12.93 us | 27.72 us | +114% (6.7x Linux) |
  | unlink | 11.71 us | 29.63 us | +153% (11.1x Linux) |
  | stat | 0.68 us | 17.68 us | +2,500% |

  This is outside D8's model (create 1.75-3.56x, unlink 1.32-3.08x). The cause is the
  unfinished reader side, not deferral itself. With deferral the mount carries an overlay, and
  `pathname_cache()` offers no cache while an overlay is set (vfs.rs, the `pathname_cache`
  method). Path-cache hits fall to 0, and small-files node reads rise from 142,573 to 392,053.
  D8's own comment says activation follows overlay readers. A fair D8 measurement needs overlay
  readers that keep the path cache.
- **Minimal fsync** (one 4 KiB data write, then once it completes one 4 KiB record and one
  flush, on the same device model): 0.163 ms, 8 KiB written in 2 write calls and 1 flush per
  fsync. That is 0.53x Linux's 0.308 ms, against 0.561 ms for today's whole-generation commit.
  The assessment's estimate was 0.23-0.52 ms; the sim is lower because its fitted flush after
  small writes (about 104 us for 2 calls) is below the profile's 137 us. The second-flush
  fallback would add a flush between the data and the record, about +0.07 ms on the model and +0.14 ms at the profile's flush cost.

### Deviations from the brief

- "breenfs.md section 4" has no file of that name in the repository; crash images are checked
  against docs/fs/breenfs-design.md section 3's invariants by `breenfs-check --full` (the
  section 4 checker) and section 5's acceptance rule.
- Crash volumes are 64 MiB because breenfs-mkfs refuses fewer than 16,384 blocks.
- fsync durability is checked per file (POSIX) on top of whole-state prefix consistency,
  because fsync of a clean, unrelated file issues no commit.
- Torn writes keep the first half of one write's sectors with old contents after them; garbage
  tails stay with breenfs-host-tests' crash replay.
- Allocation failure uses the host allocator's size-keyed refusal at sites the host tests
  already exercise (cold node read, inode copy, dirty page, commit node), plus space-allocation
  and sync-receipt refusal, each in a child process because an infallible allocation aborts.
- The worker runs on a second virtual timeline in one host thread, not a second host thread,
  so a run is deterministic apart from native timing.
- Crash mode runs one commit-worker pass when a foreground parks on a commit wait, since no
  worker thread runs there (a create with a replay backlog otherwise waits forever).
- The sim mounts with `mount_writable` and does not call `init_service`, as the host tests do;
  the boot flag affects only receipts.
- `calibrate-device` was not built; the device constants were fitted by hand to the profile's
  Block I/O tables and are checked in costs.rs's comment.
- `quick` runs at reduced scale (2,000 files, 128 MiB), so its rows are for A/B comparison;
  calibration uses `full`.
- The rig's second dirty-pool writer (WRITER_MOUNTS=2) is an assumption the rig does not record.

## M0 design and M1 prototype (2026-12-06)

The design is `design.md` in this directory and the iteration log is `iterations.md`. M1
(fsync on the journal) is in the tree behind `journal_apply::FEATURE`, which a production
kernel never sets; the simulator turns it on with `BREENFS_SIM_JOURNAL=1`, and a test kernel
built with `BREENIX_BREENFS_JOURNAL=1` sets it for boot mounts (the rig check, `rig-check-1.md`).
The DEV-297(3) review fixes are in design 10.3, each with its check. At full scale with the
feature on: fsync 0.103 ms simulated (0.137-0.320 ms after design 9.1's bias corrections), 1
flush and 8 KiB per 4 KiB fsync, flat across 21 aging rounds; crash 6,449 images with 0
failures (4,102 replays); ENOSPC 7 of 7 including `fsync-fill`, `rewrite-replay` and
`read-only-replay`; faults 8 of 8 including `journal-append` and `journal-scan`. With the
feature off the tree measures as main (fsync 0.560 ms, crash 15,309 images with 0 failures).
The simulator's fsync aging is the buffer cache's whole-cache scan per commit (design 9.2,
`variants/cache-dirty-list.patch`).

Rig check 1 (`rig-check-1.md`, one sitting, 3 pairs): fsync's paired median moved from 1.205 to
0.272 (Breenix 0.787 -> 0.160 ms); create (4.451 -> 6.673) and sequential-write (1.600 ->
1.810) show no change by their intervals. Create's samples are bimodal: the fast ones did not
move and the checkpoint-overlapped ones grew. That cause is open, and the simulator at the
rig's fsync count does not reproduce it (iteration 21).

## M2 calibration and first M2 pieces (2026-12-06, evening)

Brief: DEV-297(7) calibration, then M2 in the simulator (5a-5d and the front end). State at the
end of this round, for a fresh session:

- **Calibration.** `tools/breenfs-sim/calibration.json` is the gate's output at 1481dbd9e (quiet
  host, load 7.6 -> 8.4): create +7.8%, stat -10.3%, unlink -14.7%, fsync -12.3%,
  sequential-write +22.8%, sequential-read -5.9% against rig check 1's before half (round-1
  medians, `report.rs` `rig`). The mmap FS part (-64.1%) cannot be calibrated from rig check 1
  (no file-map profile). Counters 4 of 7: the warmed small-files commits (3) and warmed
  sequential publications (8) match rig check 1's journal-build profile; the fresh
  sequential publications and flushes (8/16 against main 42b5f29d0's 12/24) and the
  path-cache invalidations (70,000 against 70,735) miss. Verdict: fail. Constants, sources
  and the reasons: design 9.3. Run the gate with `tools/breenfs-sim/quiet-gate.sh WORKTREE OUT`
  (it waits for a 1-minute load below 8 and refuses a run that ends at 12 or more), then
  `breenfs-sim calibration OUT/full.json --quick-secs S --full-secs S --out
  tools/breenfs-sim/calibration.json`; `tools/breenfs-sim/scripts/cal-summary.py` prints it.
- **M2 numbers at 1481dbd9e** (journal and per-file entries on, quiet host, iteration 38; the
  four rows are calibrated at that head): create 15.61 us (target 4.9), unlink 16.18 us
  (3.2), stat 1.069 us (0.62), fsync 0.103 ms (M1's 0.37 ms). Create and unlink are limited
  by the foreground B-tree edit and reservation walks the front end removes (design 10.2);
  stat by the path-cache hit itself.
- **Clock.** Native segments use the thread's CPU clock (engine.rs `cpu_now`). Loaded hosts
  still move rows 10-30%, so compare A/B runs taken back to back.
- **New simulator tools.** `breenfs-sim sitting` (the rig sitting on one mount), per-syscall time
  in the JSON (`sys.<name>.n` and `.ns`), the foreground mount-lock hold counter
  (`locks.fg_holds`, `locks.fg_hold_ns`, device waits included), `BREENFS_SIM_PER_FILE=1` (5c)
  and `BREENFS_SIM_FSYNC_WRITERS=K` (K other files written before each fsync).
- **5d, group commit (done):** entry built under the mount lock, written and flushed outside
  it, one entry in flight (design 3.8). Mount-lock hold per fsync 105.8 -> 4.9 us.
- **5b, sequence-addressed records (done):** ring region, record numbers, superblock
  `journal_head`/`journal_record` at bytes 320/328, fsync during a frozen checkpoint (design
  3.7). Host test `journal_fsync_during_a_frozen_checkpoint_survives_either_install_outcome`.
- **5c, per-file entries (on by default since iteration 36):** `journal_apply::PER_FILE`. With 8
  other writers, 8,320 against 41,088 bytes and 0.103 against 0.119 ms per fsync. The crash
  checker applies design 3.1's statement to them (`allowed_per_file`, open question 8 decided
  as option b): full set 6,509/0, 274 by that rule only. `BREENFS_SIM_PER_FILE=0` gives M1's
  entries and the whole-state rule.
- **5a, out-of-line data (not started):** design 3.3 and 3.4 hold the plan. It needs extent
  writes of data outside a checkpoint and the `DataComplete` token type. Its crash mode is
  the existing per-epoch subset family (`crash.rs` `subsets`: the 2^n subsets of an epoch of n <= 8
  writes, else prefixes, single omissions and singles, plus torn writes), which
  already persists the entry without the data written before it in the same epoch.
- **Front end (not started):** design 10.2 gives floors from the measured breakdown.
- **Overlapped worker (iteration 33):** the worker passes run on a second host thread
  (`engine::overlap`, `world.rs` `OverlapWorker`), handing the virtual clock over at device
  waits and contended locks; `BREENFS_SIM_OVERLAP=0` restores the inline passes. The `warmed`
  sitting in `full` reproduces the rig profile's grant backlog (3 small-files commits per
  sample). The crash suite still does not fsync inside a frozen window (host tests cover it).
- **Fault checks fixed (iteration 36):** `journal-scan` had read the base volume's old entry
  at the region's start and passed by an unrelated allocation; it now reads the fsync's entry
  at the ring's head. `node-read` takes the per-file rule.


## DEV-298 round (2026-12-06, night)

Brief: DEV-298 (3a, 3b, 3f, 3g, one rig sitting for 3c-3e), 5a, then the front end. State for a
fresh session:

- **3a** was done in the previous round (per-file rule, iteration 36). **3f** is in 24a1265cb:
  a read-only mount of a journalled volume with a live writer gets EBUSY (sim case
  `read-only-replay`, iteration 39).
- **Rig sitting 2** (22:30-22:31 ET, one lock hold, load 7.8): outputs in the cache directory
  `breenfs-v2/s2/sitting/` (main-fresh, main-round, head-round, each with `fs-samples.tsv`
  from `profile_rig.py --samples 8 --profile-cases small-files`). Create's slow mode is
  FS-side: a foreground create or unlink parks in `reserve_with_pressure` until the frozen
  generation installs (`ReleaseViewBusy` for unlink's release, the pending-denial wait for
  create). Main: create waits 49-72 ms in 6 of 8 samples; journal build: create waits under
  2.1 ms, unlink waits 76-122 ms in the 4 samples with a checkpoint (iteration 41).
- **Gate at 5b6aaab** (iteration 42, design 9.4): six rows within 25% and quotable under 3g;
  mmap FS part and three counters fail; verdict fail. The fresh sequential references (12, 24)
  were re-confirmed on main 35bb0df7d. The mmap row is still unquotable (open question 10).
- **5a (done, 5b6aaabba):** run area in the ring after the entry (header version 2, DATA_REF
  with per-block CRC, `ScanEnd::Data`), inline up to 256 KiB, out of line up to 2 MiB
  (`journal::OUT_OF_LINE_MAX`). Crash mode of 3b in `crash.rs` (`RANDOM_SUBSETS`,
  `BLOCK_DROPS`, stale ring fill in `base_volume`). Full set with the journal 10,216/0;
  negative control 9/196; one flush (`journal::DATA_FLUSH` false). 400 KB fsync 0.516 ms
  against 0.805 ms with the journal off (`BREENFS_SIM_FSYNC_BYTES=N`).
- **Front end (first cut, design 7.1, iterations 43-50):** `kernel/src/fs/breenfs/front.rs` is
  the overlay (`Namespace`); vfs.rs's `front_*` functions are the rest (`front_create_open`,
  `front_unlink`, `front_settled`, `front_materialize`, `front_read_directory`,
  `MountState::front_grant`). Off in the kernel; on in the simulator with
  `BREENFS_SIM_JOURNAL=1 BREENFS_SIM_FRONT=1`, whose report prints a `front:` line (creates,
  unlinks, applied, materialized, waits, declines by cause). Full scale: create 21.12 us
  (target 4.9, journal only 16.39), unlink 4.86 (target 3.2, journal only 16.88), stat 1.77
  (target 0.62), fsync 0.103 ms; crash 10,216/0, ENOSPC 8/8 (with `front-readdir`), faults
  pass. Targets not met, so rig check 2 was not taken. Next: the write after a front-end
  create waits and spends 6.3 us outside its operation while the case's checkpoints run
  (design 12 Q13); the walk row (Q14); grants (Q15).
- **Diagnostic recipe used this round:** `#[track_caller]` on `foreground_lock`,
  `mutation_admission_lock`, `passes` and `front_settled`, with a static per-line counter
  printed by the report, attributes settles to callers in one run; it was removed before the
  commit (`edit_front14.py` in the cache directory applies and undoes it).
- **Measurement worktree:** a detached worktree beside this one (`fs-v2-headrig-20261206`)
  holds the head being measured, so gate and rig runs do not build an edited tree.

## DEV-299 round (2026-12-07)

Brief: DEV-299 (3b-3g) on this branch; the journal (M1, 5a, 3f) is being carved into its own PR
(`fs/breenfs-journal-20261207`, #3604) by another lane. When that merges, merge origin/main and
keep main's version of the overlapping files. State for a fresh session:

- **Corrections to the previous round.** The write's 6.3 us "outside its operation" was a
  clock mismatch: spans read the host's wall clock, syscall times the simulator's virtual clock
  (`mutation_cost::now` now reads the installed host clock first). On one clock the write's time
  was waiting: writes refused space while N was frozen parked until N's install. The "worker
  held the mount lock 44.6 ms" was the device publication lock across write-cached and flush,
  which no foreground call takes; the worker's state-lock holds are about 1.7 us each (design 6).
  The simulator now names the state lock by address (`measurement::state_lock`) and no longer
  lets the publication lock delay foreground attempts.
- **3b (done, bc49da51a):** no state lock across apply (the front list is applied in
  `prepare_attempt`); a frozen generation's grants settle at its preparation (`settle_prepared`,
  host test `journal_frozen_grants_settle_at_preparation`); write-path stage marks
  (`write-entry`, `-admit`, `-pages`, `-inode`, `-copy`, `-attrs`).
- **3c (done):** `MountState::open_grants_due` counts only the open generation's grants on a
  journalled mount. Front-end grants are priced on the set of tree nodes the changed objects'
  key ranges reach (`btree::object_nodes`), and a write to a front-created file joins that
  bound (`front_data_grant`) (design 7.1).
- **3d (done):** calibration reports the mmap row with `"gated": false`.
- **Step 3 (re-judged, targets not met):** design 7.1's attribution table. Rows at bc49da51a,
  loaded host: create 12.07 us (4.9), unlink 6.51 (3.2), stat 1.530 (0.62), fsync 0.104 ms;
  crash small 196/0, ENOSPC 8/8. Create's parts are each about a microsecond (namei 2.75, the
  front create 4.14, descriptor and syscall 1.30, write 3.73). Rig check 2 not taken. Design
  12 Q16 asks whether the targets should be re-set per part. Judgement run (`full`, quiet host,
  a4981b594, `runs/final-full.txt` in the cache directory): create 10.57 us, unlink 5.85, stat
  1.333, fsync 0.104 ms; crash full 10,216/0, ENOSPC and faults 0 failures; walk 53.6 ms per
  10,000 (Q17: a readdir settles a frozen front-end list in the foreground).
- **3f (735 invalidations):** 606 are the small-files case's own setup and removal (101
  mkdirs, 101 removals, 3 each), which the rig's capture window holds and the timed loops do not
  (simulator `invalidations_whole` 70,606; design 9.5). Per-site counters
  (`path_invalidations`, profile kernels and the simulator) split the remaining 129 in the
  sitting.
- **Sitting 3 (DEV-299(3e, 3f)), predictions written before it ran.** Plan: one hold of
  `breenix-bench-sitting` (`sitting3.sh` in the cache directory). The walk is profiled (8
  samples) on 659ce0706 (hl-buddy's commit) and on 8cfc841dd (hl-main's) with the
  profile-only site counters as a scratch commit (8218e4296, not pushed); 8 unprofiled
  small-files samples on that tree give the counters. Predictions: (W1) the walk's EL0 time
  differs by 3% or less between the commits, so the rise is in the kernel; (W2) getdents64's
  per-call time is higher on 8cfc841dd and covers at least 60% of the 0.14 ms median rise;
  if instead a checkpoint the creates requested overlaps the walk, the walk samples with
  commits show it (W3), and if the directory opens rose, openat's time shows it (W4). (I1) the
  129 invalidations beyond the case's 70,606 are mostly touches (reads' atime in the window),
  with names at most 10 and attrs plus replace at most 30 (the 3 creates, 2 renames and 3
  setattrs outside the case directory).
- **Sitting 3 (11:53-12:22 ET, one hold of `breenix-bench-sitting`, load 7.97 at start).**
  This branch's rig (`profile_rig.py --samples`) ran against each tree's build inputs
  (`BREENIX_BENCH_SOURCE_TREE`), since the older trees' rig lacks `--samples`; outputs in the
  cache directory's `s3/`. A first attempt at 11:10 found another lane holding the lock and
  `deploy-lock run` returned at once (exit 3); `sitting3.sh` now waits for the lock.
  - **Walk (3e).** Profiled walk medians: 659ce0706 2.330 ms [2.189, 2.747], 8cfc841dd 2.147 ms
    [2.060, 2.665] (8 samples each, 95% bootstrap intervals; no change). getdents64 per call
    8.66 against 7.41 us (its 428 calls per sample include the cleanup's reads), openat and
    close unchanged, user samples 18 against 18.5. W1 held (user time the same); W2 did not
    (getdents64 is not slower on 8cfc841dd); W3 and W4 find no difference (commits per walk sample
    10 against 8, openat the same). So the profile attributes 0 ms of the rise to a change in
    the walk's own path. The headline rise is real (paired medians 1.546 [1.518, 1.622] and
    1.804 [1.691, 1.830]) and splits into Breenix's pooled median +7.0% (1.951 -> 2.088 ms)
    and Linux's -4.4%; in the headlines the walk runs after the round's other cases, here
    alone, so what the earlier cases leave behind (a checkpoint backlog) is the remaining
    candidate. The gate's walk row is referenced to hl-main's 2.0875 ms (report.rs).
  - **Invalidations (3f).** 8 small-files samples on 8cfc841dd with the site counters: 70,733
    to 70,753, split name 10,105, attrs 30,319, replace 30,209, touch 100 in the quietest
    samples, against the simulator's whole case 10,101 / 30,303 / 30,202 / 0. The 127 beyond
    the case's 606 are 100 touches, the same in each sample, and 27 names, attrs and replaces
    from the operations outside the case directory (2 or 3 renames, 5 to 12 setattrs, 3
    creates per sample). I1 held. Which call makes the 100 touches (a read's atime, a fill, a
    FIFO) is not split; the simulator makes none.
- **Journal merge (1e040bef6).** #3604 merged at 11:51 ET; origin/main was merged with main's
  version kept where both changed the same lines (the journal on by default, the build-time
  switch gone, #3604's review fix and test). After it the branch's kernel diff against main is
  the front end and the DEV-299 changes only. The simulator now runs with the journal unless
  `BREENFS_SIM_JOURNAL=0`.
- **Simulator tools added:** `sys.<call>.<part>` (open.namei, open.create, unlink.fs,
  stat.cached); `holds.<label>` (mount-lock holds by phase); `invalidations_whole` and
  `invalidation_sites_whole` in the sitting's per-sample JSON. Cache-directory helpers
  (the lane's local cache directory): `runfull.sh NAME [env]`,
  `runchecks.sh NAME [SET]`, `scripts/attr.py RUN.json`, `kbuild.sh`, `scripts/invdelta.py
  SITTING_DIR CASE` (counter deltas per sample of a sitting's captures), `scripts/hlrows.py`
  (both headlines' rows).
- **Temporary diagnostics used and removed:** `diag_create.py apply|undo` splits the front
  create's operation; `diag_walk.py apply|undo` counts front-end settles by caller line
  inside the walk's timed loop only.
- **Q17 decided in the lane (90167a887, iterations 66-67).** The walk's settle came from
  `parent()` (the VFS fills a listing's `..` through it), which settled the open generation's
  list of the walk's own setup creates. There was no frozen list, so the question's premise
  and the judgement run's explanation were wrong. `parent()` now uses `front_metadata`. The
  `front-readdir` ENOSPC case asks the root's parent and fails on the old code. `full` at
  90167a887 (load 6.9 -> 12.9): walk 1.878 ms per 10,000 (rig 2.0875), 0 node writes in the
  timed walk; create 12.06, unlink 6.68, stat 1.681 us (load-inflated against iteration 65's
  quiet 10.57 / 5.85 / 1.333); crash full 10,216/0; ENOSPC and faults 0 failures; host tests
  493 and 701 pass; six kernel builds exit 0 with no new warnings
  (`verify-90167a887/summary.txt` in the cache directory, run by `verify2.sh TAG`). The
  ledger report of 12:58 ET predates this and lists Q17 as open.
- **Where to go next.** Open question 16 (re-set the targets per part, or have the front end
  take on namei, descriptor and path-cache work) waits on the coordinator. Create, unlink and
  stat are still above target, so rig check 2 waits too.

## DEV-301 round (2026-12-07, afternoon)

Brief: DEV-301(2), step 1: this lane owns BreenFS's share of create and unlink; the VFS
share (namei, descriptor and syscall, path-cache hit, stat) is fs/vfs-fastpath-20261207's.
Targets written first in design 12 Q16: front create (`sys.open.create`) 4.14 -> 1.5 us,
front unlink (`sys.unlink.fs`) 4.66 -> 2.33 us. Iterations 68-77.

- **Kept (62183c84b):** W1, `btree::object_nodes` finds the children an object can be in by
  two binary searches; W2, one name check per front create (`OpenFiles::front_vacant`), no
  second bucket search or directory read in `front_birth`, the parent's inode passed in; I3,
  `MountState::directory_inode` reads the directory without a notification share, the unlink
  takes one share before the victim's open check, and its tree lookup skips the directory
  read (`Files::lookup_entry`); I4, the overlay's set calls search once.
- **Reverted for no change:** a 0-block grant without the ledger call (71); the bucket
  scanned in place (72); the unlink's cache forget without the inode read and a one-search
  get-or-insert (74); two simulator-fidelity changes, a static hold label (75) and a radix
  table for host frame descriptors (77).
- **How to measure here.** Single full-scale runs move 25% with where the host places the
  niced process. Read the pieces from small-files sittings (`sitting --cases small-files
  --rounds 3`, journal and front end on; each sample's `sys.*` parts are in its detail now)
  as medians and as ratios to namei, which neither side of an A/B changes. Sittings are
  bimodal: mode B is the deferred list reaching FRONT_MAX during the unlinks while a commit
  is in flight, and those unlinks wait for its publication (16-18 us each; the sitting
  detail's `holds.*` and `locks.*` show the mount lock is not what they wait on). Scripts in
  the lane's local cache directory `m2f/`: `sitab.sh NAME A B [pairs]
  [rounds]`, `sitpieces.py`, `headsum.py`, `stalls.py`, `spans.py OP`, `keys.py REGEX`,
  `profile.sh NAME` with `tree.py SAMPLE REGEX`, and `rundiag.sh` for temporary splits.
- **Result at 62183c84b (nine sittings):** front create 2.33-3.35 us (namei ratio
  1.02-1.16; base 8a3ba5cc4 1.56-1.57); front unlink 3.14-4.44 us (1.11-1.65; base
  1.71-1.95). Neither target is met. The create's sum in the same sittings is 8.5-12.6 us, so
  rig check 2 was not taken.
- **Where the create's time is.** The mount lock 0.3-0.4 us, the path-cache publish 0.49
  (VFS), `edited` 0.29, the name check 0.26, the grant 0.2-0.3, the overlay inserts about
  0.6, the close-notification share 0.18. Taking out the largest (0.6) still leaves the
  create at 1.7-2.7 us, so the 1.5 us target needs several parts moved out of the call; that
  is design 12 Q16's open question.
- **Checks at 178ef58c9 (iteration 78; origin/main's #3608 merged, no conflict):**
  breenfs-host-tests 495 and vfs-host-tests 702 pass; six kernel builds exit 0 with no new
  warnings; `full` (journal and front end, load 6.71): create 9.94 us, unlink 5.27, stat
  1.420, fsync 0.104 ms, walk 1.769 ms per 10,000; crash full 10,218/0, ENOSPC and faults 0
  failures (`verify-178ef58c9/summary.txt` in the cache directory, run by `verify3.sh TAG`,
  which sets the job limits itself).

## DEV-302 round (2026-12-07, evening)

Brief: DEV-302(5). Move parts of create out of the call where that cuts the front create
toward 1.5 us (DEV-301(2)); cancel a create and its unlink in the same open generation with
its crash-consistency work; take rig check 2 only when the summed pieces predict a create at
or below 6 us. Iterations 79-93.

- **Merges.** origin/main at 17db35156 (#3608 journal fixes, #3609 VFS fast path; the
  simulator's open and stat keep main's structure with this branch's part counters) and at
  5ec604281 (#3610, #3612 and the data-block checksum interleave; `open` keeps the front-end
  pass and takes main's `open_locked` argument).
- **Cancellation (8bd1666fe, design 7.2).** Births in the overlay, `Change::Vanished` and
  `Change::Cancelled`, `Files::front_vanished`, `front_cancellable` and `front_cancel`; the
  ten CANCEL crash workloads recorded from a quiet second run; the ENOSPC case
  `front-cancel`; mutants `noremove` and `noindex` each caught (`m2f/mut_cancel.py`).
- **Create cuts (c8c2b7626).** The grant prices a run of 64 inode numbers in one walk
  (`object_nodes` takes a range); the create refreshes only the directory in `edited`. Split
  (diag 4 and 5): grant 258 -> 96 ns. The third cut, no share of node notifications in the
  front create, was reverted in a42855f3c: the timed walk's opens drained the setup creates'
  notifications instead (walk 1.8 -> 3.0 ms per 10,000, iteration 92).
- **Simulator fidelity (a53e81e24).** Under cfg(test) `write_part_bytes` locked the state to
  read the dirty pool, a lock per write the kernel does not take; the mount keeps a
  test-only pool handle. Write-entry 0.38 -> 0.003 us.
- **Reverted for no change or worse:** the publication request on the deferred list's length (84);
  FRONT_MAX 65,536 (86: namei and write slower with the bigger overlay); the overlay's name
  map keyed by directory and hash inline (88, patch in `m2f/nk1.patch`).
- **Sittings are bimodal by the worker, not by the code (85).** In samples where the unlinks
  stall on a full list (the merge base only), the checkpoint runs while the foreground waits,
  and the other pieces are low (namei 0.70, write 1.91 us). With a checkpoint running beside
  the foreground, each mount-lock acquisition costs about 0.3 us (diag 6) and namei, write and
  stat.cached rise together. Compare A/B sittings mode for mode, and read
  `sitseries.py` (per-sample pieces) and `sitkeys.py PREFIX` (detail keys side by side).
- **Pieces against the targets.** Final sittings at a42855f3c on the journalled image, base 493f503ea
  against head (2 pairs, load 5.5 -> 11.8): front create 3.20, 3.55 -> 3.34, 3.47 us (target
  1.5); front unlink 4.11, 4.40 -> 4.40, 4.59 us (target 2.33); write 4.14, 4.06 -> 3.71,
  3.85 us. Neither target is met; only the write moved (W1).
- **Rig check 2 not taken.** The create's sum in the final sittings is 10.3-10.6 us; at lower
  load in iteration 89's sittings it read 6.7-7.1 us. Both are above 6 us.
- **The simulator's image after #3610.** The simulator uses the journal only on a
  journalled image; its default image (the rig's root for main 42b5f29d0) is v1, and a `full`
  on it measures the v1 path (fsync 0.572 ms). Pass a converted clone:
  `BREENFS_SIM_IMAGE=<cache>/root-42b5f29d0-journal.raw` (made with `cp -c` and
  `tools/breenfs/target/release/breenfs-convert`); `verify3.sh`, `verify4.sh` and
  `sitab.sh` set it.
- **Host-test budget race.** `d8_accepted_prefix_retries_while_the_normal_heap_is_refusing`
  failed once in a parallel breenfs-host-tests run at 8bd1666fe (ENOMEM from
  `Deferred::new`) and passes alone: the D8 tests share the process-global workspace budget
  (`kernel/src/memory/checkpoint.rs`, ram/8 with 8 MiB per workspace). Not this branch's code.
- **Checks at a42855f3c.** breenfs-host-tests 496 and vfs-host-tests 707 pass; six kernel
  builds exit 0 with no new warnings; `full` on the journalled image: create 8.40 us, unlink
  4.96, stat 0.946, fsync 0.104 ms, walk 2.039 ms per 10,000; crash full 10,314/0; ENOSPC and
  faults 0 failures (`verify-a42855f3c/summary.txt`).

## DEV-303 round (2026-12-07, evening)

Brief: DEV-303(3), the checkpoint's apply and publication without the mount lock the
foreground takes (Q16's answer), designed in design 6.1, built and measured in the
simulator; then cancellation coverage at full scale; rig check 2 only when the summed pieces
predict a create at or below 6 us. Iterations 94-106.

- **Merge.** origin/main at 6070a2b14 (#3610, #3612, #3613: the orphan backlog asks for a
  checkpoint), main's version of their files; commit_thread 5/5 and frozen_generation 18 pass
  at the merge (3bdc846db).
- **What the 0.3 us per acquisition was.** A per-call phase split (`sys.X.p0`/`.p1`/`.p2` in
  the simulator) shows no per-call cost of a checkpoint beside the foreground. The rise was
  one foreground call per install waiting 3.6-4.4 ms while the worker replayed N+1's record
  (about 8,000 records, 98% of the time) in 8-record shares under the lock, retaking it at
  once from its freeze loop.
- **Design 6.1, built.** The worker takes the log's records in up to 4 rounds without the
  lock (`ReplayLog::take_records` moves pages), applies the rest from a cursor at most 8
  records a hold, swaps in the hold that applies the last record, then clears N's refresh
  list in shares. A refusal parks the segments in `MountState` and the next pass restarts
  from the seed (DEV-88(3)). A D8 funded mount keeps the shares path. Holds over 100 us that
  remain: freeze and install (100-334 us) and the overlay prune at landing (0-174 us, Q18).
- **Defects found on the way, fixed.** Two installs in three had no replay copy and fell
  back to shares (the worker now makes it from the seed). A freeze that moved a full
  front-end list did not wake the creates waiting on it, which slept 88-113 ms to the
  preparation's grant settlement. The completion dropped N's front-end list (up to 16,225
  records, 42-324 us) under the lock; the worker now holds a reference and drops it after.
- **Simulator fidelity.** A foreground parked in a commit wait resumed only at the worker's
  next device call or pass end; it now resumes when the worker, holding no lock, has moved
  the wait's epoch. Without it a long CPU-only worker pass held the parked foreground until the pass ended (95.6 ms in one trace, iteration 99).
  `locks.fg_mount_long_waits` counts foreground lock waits over 100 us.
- **Switches.** `BREENFS_SIM_REPLAY_SHARES=1` runs the shares path in the simulator (the
  A/B); host checks pick `measurement::ReplayMode` per mount (`Away`, `Shares`, `Deferred`).
- **Pieces (final A/B, 3 alternating pairs, 24 samples each, load 15 -> 11).** Pooled sitting
  medians off-lock against shares: namei 1.61 against 1.77 us, front create 3.09 against
  2.95, write 3.65 against 3.55, front unlink 3.49 against 3.89, stat 1.31 against 1.27,
  stat.cached 0.38 against 0.36. Off-lock by phase (no checkpoint, frozen, replay pending): namei
  1.66, 1.66, 1.49; front create 2.98, 3.22, 2.92; write 3.67, 3.76, 3.55. Worker lock time
  per sample 1.45 ms against 3.25 (max 2.94 against 47.2). The pairs do not separate any
  piece at this host noise (stat.cached moves 0.30-0.38 us between sittings).
- **Rig check 2 not taken.** The create's sum in the final A/B is 10.4 us (open 6.48: namei
  1.61, front create 3.09, descriptor and syscall 1.78; write 3.65; close 0.31).
- **Tools** (cache `dev303/`): `sit.sh NAME PAIRS ROUNDS side=bin[:ENV]`, `abs.py DIR SIDE...`
  (pieces by phase and lock figures), `persit.py` (per sitting), `longwaits.py` (samples
  with lock waits over 100 us and their holds), `bld.sh NAME [DIAG.py]`.
- **Checks at the round's code state.** breenfs-host-tests 500 and vfs-host-tests 711 pass
  (each with the 4 off-lock checks added); the simulator builds with 0 warnings; six kernel
  builds exit 0 with no new warnings (`verify-dev303b/summary.txt`).
- **Full scale (step 2), one `full` run at the round's code state** (journal and front end,
  journalled image, load 7.17 at start): create 7.18 us, unlink 4.34, stat 1.137, fsync
  0.103 ms, walk 2.103 ms per 10,000 (aging rounds 2.02-2.88); crash full set 10,314 of
  10,314; ENOSPC and fault sites 0 failures; full-list waits 0. Cancellation coverage: 89,212
  of 558,959 unlinks cancelled their create (16.0%), against 35,460 (6.3%) at a42855f3c. Both
  are single runs at different code states; this round did not isolate what moved the count.
  Against a42855f3c's run, create 8.40 and unlink 4.96 are lower and stat 0.946 is higher;
  single `full` runs of one binary move up to 25%, so these are not separated either.
- **Claim discipline.**

  ```
  claim-lint: scripts/claim-lint.py                          -> exit 1 (26 wording findings, reworded)
  claim-lint: scripts/claim-lint.py                          -> exit 0
  claim-lint: scripts/claim-lint.py --commit-msg <msg>       -> exit 0
  claim-lint: scripts/claim-lint.py --files <pr-body>        -> exit 1 (1 unquantified "none", reworded)
  claim-lint: scripts/claim-lint.py --files <pr-body>        -> exit 0
  ```

## DEV-304 round (2026-12-07, night)

Brief: DEV-304(4), rig check 2 now (the piece-sum gate withdrawn), predictions first; carve the
front end if create or unlink moves and no row moves up. Iterations 107-112; the record is
`rig-check-2.md`.

- **Merges.** origin/main a0e9ae9c6 (#3615 zero-copy read, no conflict) and 4ab9c4c54 (#3614,
  #3617, the CRC loop, RIG.md's PGO stage input; `mutation_cost::now` takes main's text, the
  simulator's `observe` keeps both arms).
- **Stage inputs.** RIG.md's `ak5-gnuhash-20261130` holds the control build and main's K5 record
  pins the PGO build since #3605, so `--rustc` staging refused it. Both halves were built as the
  headline of record was (its K5 PGO directory, the verified launcher and driver reused,
  `rust-fork-e6`, the E6 toolchain); RIG.md on main now says the same (d31c0d5db).
- **Test-build switch.** `BREENIX_BREENFS_FRONT=1` at kernel build time sets `cfg(breenfs_front)`
  and boot mounts turn `front::FEATURE` on (draft only; the carve turns it on by default).
- **Worker stack overflow (found by the rig, fixed code first).** Sitting a's after half lost its
  guest: the commit worker faulted in its guard page. The repository's static budget
  (`tests/arm64_breenfs_boot_stack_test.py`) read 166,128 of 131,072 bytes on the head and 92,960
  on main: DEV-303's off-lock replay ran from the tail of `write_and_install`, so `replay_off_lock`
  (40,464) and `materialized` (34,672) stacked on the publication's frames. That round never ran
  the budget, and host threads' stacks hide it from the simulator and host tests. Fixed in
  f315ca2a9 (iteration 109); a new budget covers the replay down to `replay_failed`. Run the
  budget at every code state that touches the worker's path:
  `python3 tests/arm64_breenfs_boot_stack_test.py KERNEL --objdump /opt/homebrew/opt/llvm/bin/llvm-objdump`.
- **Rig check 2, sitting b (main 4ab9c4c54 against dd580df17).** Paired medians [95%]: create
  5.493 [4.416, 5.884] -> 2.526 [1.533, 2.814] and unlink 5.316 [5.199, 5.613] -> 1.408 [1.257,
  1.503], both moved down; stat, fsync and walk no change. Breenix per file: create 22.61 ->
  10.45 us, unlink 14.93 -> 3.98 us. Predictions held for create, unlink, stat and fsync by
  verdict; walk was predicted up 17-26% and the rig shows no change.
- **Carve.** `fs/breenfs-front-20261207` from origin/main 4ab9c4c54: this branch's diff with the
  front end on by default, the test-build switch removed, and the simulator's
  `BREENFS_SIM_FRONT=0` to turn it off. Opened ready as #3618 at 787d78759; merged to main as
  71da810d7 (DEV-305(1)), with the review's `finish_trim` fix (72064f369). Merged into this draft
  on Dec 8 keeping main's version of the 6 carved files, so the draft's code now equals main's and
  the front end is on by default here too.
- **Orphan backlog with the front end on (found by the carve's host tests).** #3613's test
  failed with the front end on: 0 tree orphans where it expected 1,025. A front-end unlink of a
  closed file defers its tree edit, so the tree gains no ORPHAN or INODE item for lookups to
  descend, and the checkpoint that applies the removes reclaims them in the same preparation.
  The fsync ask (`ORPHAN_BACKLOG`) therefore covers only the unlinks the front end declines
  (open files, more than one link, more than one ROOT, staging, a failed mount), and the
  front end's own ask at `FRONT_REQUEST` bounds the deferred removes. The test now runs on a
  mount without the front end (it drops the empty namespace before any operation, as a mount
  with `front::FEATURE` off never builds one); a second test checks the front end's side: 1,025
  deferred unlinks, no tree orphan and no ask at the fsync, none left after their checkpoint.
  Unlinking open files instead was tried and does not test the same thing: those orphans take
  the priced path, and one checkpoint reclaimed 8 of 1,025.
- **Front-end counters in `full` follow host load.** The `front:` line of `full` sums the
  threaded rows and aging rounds as well as the crash set. Over the same front-end code, 3 runs
  read: 6,019 cancellations and 323 full-list waits while a host-test build of ours ran beside
  it; 115,987 and 0 at a host load near 25 from other work; 100,680 and 80 with nothing of ours
  beside it (the carve's final checks, load 7.7-11). The crash set's own counters (10,698
  creates, 8 cancelled) are the same in 3 of 3. These counters are not a quotable measure of
  the front end; the rig and the sitting are.
- **Tools** (cache `rc2/`): `predict.sh PAIRS DIR` (simulator sittings shaped like a rig half,
  both commits), `simsit.py`, `build2.sh` and `build_pgo.py` (PGO rig builds of both trees),
  `gate.sh SECS` (the start gate), `sitting.sh` (RC2_LETTER), `paired_boot.py`, `samples.py RUN`
  (per-sample create, unlink and stat), `deepest.py KERNEL NAME` (heaviest direct-call chain
  below a function), `verify-carve.sh REPO TAG`.

## DEV-305 round (2026-12-08)

Brief: DEV-305(4), attribute create and unlink per piece in the simulator at main, fix the
largest piece and then the next (one commit each), then rig check 3 after headline d releases
the rig. Iterations 114 onward; the rig record is `rig-check-3.md`.

- **Merge.** origin/main 71da810d7 (#3618 and its `finish_trim` fix) merged as 4012f907a,
  keeping main's version of the 6 carved files.
- **Simulator fidelity.** A part's syscall record (`open.namei`, `unlink.fs`) was made on the
  foreground clock inside the syscall holding it; now off the clock (iteration 115).
- **Attribution at main** (d76381108, 48 samples, `scripts/attr.py`): create 9.54 us per file,
  2.28x Linux's 4.18 us: write data path 3.03 (pages 0.95, reservation 0.55, admit 0.47, copy
  0.44, inode 0.37), namei 1.43, open state and path-cache publish 1.06, descriptor work 0.92,
  mount lock 0.72, front checks 0.62, overlay 0.46, signal 0.26, journal 0.11. Unlink 5.26 us,
  1.86x Linux's 2.82 us: walk and path copy 1.40, front checks 1.15, finish 0.72, overlay and
  path-cache invalidation 0.72, mount lock 0.43, signal 0.36, journal 0.02. The checkpoint's
  share is 0.19 us per file.
- **Deviation from the brief.** The largest create piece by span, the write data path, has no
  single cause above about 0.3 us, so the fixes take the largest single cause in each row: the
  create's negative terminal lookup (65% of its namei) and the unlink's walk.
- **Fix 1: create's negative lookup** (iteration 117). An `O_CREAT` open without `O_EXCL`
  probes its last component in the path cache and does not ask the filesystem on a miss;
  `create_open` reports EEXIST for an existing name, and the open retries once as a plain
  lookup. Create 9.33 -> 8.24 us per file in the simulator.
- **Fix 2: unlink's walk** (iteration 118). Plain unlink of an absolute path takes its parent
  from the cached prefix, as a cached lookup does; a miss or a declined edit takes the full
  walk. Unlink 4.81 -> 3.01 us per file in the simulator (its walk 1.03 -> 0.10). Create fell
  too (8.73 -> 6.72 us), from scheduling rather than the create path: BreenFS also commits on a
  timer (`COMMIT_INTERVAL_NS`), the shorter round runs fewer checkpoints, fewer creates overlap
  one and more unlinks cancel a still-deferred create. That share follows the round's shape.
- **Host-test interference (pre-existing).** `d8_accepted_prefix_retries_while_the_normal_heap_is_refusing`
  can fail with ENOMEM at `Deferred::new` when breenfs-host-tests run in parallel: `Workspace::new`
  takes from the process-wide `WORKSPACE_BYTES` budget (ram/8, about 8 MiB per workspace), which
  other tests' workspaces share. It passes alone, and the code under test is unchanged here.
- **After fix 2** (`attr.py`, 72 samples): create 6.72 us per file (1.63x Linux): write data
  path 2.44, open state and path-cache publish 1.01, descriptor work 0.89, front checks 0.55,
  namei 0.41, overlay 0.39; unlink 3.01 us (1.07x): front checks 0.80, overlay and invalidation
  0.69, finish 0.59, signal 0.32, walk and copy 0.28. No third fix: the next pieces are either
  spread (the write path) or work that moves rather than goes (`retain_open` settling the last
  close; the cache index sweep, about 0.25 us per create and unlink together).
- **Rig check 3** (`rig-check-3.md`, sitting a, 08:24 ET, origin/main 71da810d7 against
  f92b41bad). Paired medians [95%]: unlink 1.426 [1.261, 2.101] -> 0.991 [0.771, 1.059], moved
  down; create 2.200 -> 2.150, stat 1.309 -> 1.215 and fsync 0.163 -> 0.199, no change. The 4
  verdicts were predicted. Create's rig samples split into a fast mode (5.1-6.8 us) and a slow
  one (7.5-13.3 us) in both halves; that split, not the create path, now sets create's paired
  median, and it is the next thing to attribute. RIG.md's K7 stage directory was gone from the
  cache; both halves used a clone of headline d's copy, its Cargo digest the pinned one.
- **Carve 2.** `fs/breenfs-front-2-20261208` from origin/main 71da810d7: this round's 5 commits
  cherry-picked (NOTES.md conflicts resolved to the draft's version at each commit), tree equal
  to the draft's 49299d9fd. Opened ready as #3621 at 17d492793; merged as 2386bff6f.
- **Simulator host modes.** Rig-shaped sittings (`--rounds 3 --round-size 8`) fall into a fast
  and a slow host mode on both sides (stat 0.67-0.71 against 0.88-0.94 us, which these commits
  do not touch), so compare within a mode or pool at least 4 pairs.
- **Tools** (cache `2026-12-08/breenfs-v2/`): `bld.sh NAME`, `sit.sh NAME PAIRS ROUNDS side=bin`
  (alternating sittings and `abs.py`), `attr.py`, `perfile.py`, `sample.sh` and `tree.py` (host
  profiles without observer frames), `verify.sh REPO TAG`, `predict3.sh PAIRS OUT`,
  `build3.sh` (both rig halves), `sitting3.sh` (RC3_LETTER).

## DEV-306 round (2026-12-08)

Brief: DEV-306(3), attribute create's fast and slow samples, fix the slow group's cause and then
the largest remaining piece (one commit each), then rig check 4 (`rig-check-4.md`).

- **Merge.** origin/main 2386bff6f (#3621, #3620) merged as c5953c12c; the carved files were
  already main's. origin/main 52a797650 (#3623: fork-claim follow-ups, RIG.md's toolchain
  inputs moved out of the pruned caches) merged as 50196695e.
- **What the receipts already say** (rig check 3, both halves). Linux's creates are 4.0-4.2 us in
  all 48 samples and Breenix's stat 0.60-0.77 us in 46 of 48, so the slow group is not host speed.
  The 4 creates above 24 us are the samples with a publication (600-800 device writes, 2-4
  flushes); the slow group's other samples (7.5-13.3 us) include samples with no device write at
  all (head 14, 16, 20, 23), so a publication during the create phase is not the whole cause.
  The slow group gathers in runs (head 11-16 and 19-24, base 13-16 and 19-21) rather than at
  random, so it follows state that lasts across samples.
- **Profile sitting, prediction (written before it).** main 2386bff6f, profile kernel,
  `small-files` 24 samples, each profiled, with the per-sample BreenFS spans. Predicted: the
  split reproduces (at least 4 samples above 7.5 us and 4 below 6.8 us, profile-scaled), and the
  slow samples' extra time sits in the spans that run while a frozen generation is in flight
  (write admission's replay share, foreground lock wait and materialize), not in the front
  end's namespace or room pieces (the allocator) or its check (the path-cache probe).
- **Profile sitting, result** (`rc4-prof-main-2386bff-20261208-a`, one hold of the bench lock,
  24 samples). The split reproduced: 8 samples at 6.0-7.0 us per create, 16 at 7.6-15.3 us. The
  prediction's direction was wrong: the slow samples' extra time is mount-lock waiting (create
  wait 4-7.5 us per file in the slow samples against 0.03 in the fast ones, and write admission
  2.3 against 0.24), and the holder is not the checkpoint. It is another process's `fchmod`:
  in the 24 samples the guest's log daemon (`blogd`, its append's `fchmod` and `fchown`) and
  pid 1 ran 2,775 and 1,894 PC samples in `fchmod`, against 116 in `fchmodat`, 49 in `rename`
  and 5 in `linkat`. Neither setattr nor rename was a front-end operation, so each one settled
  the whole deferred list (`front_settled`, up to 16,384 changes and a frozen list to the
  scratch fork) under the mount lock before it ran: single holds of up to 139 ms.
  In sample 2 the `fchmod` window is 71.7 ms long and holds no bbench PC sample. Whether a
  sample is slow is whether such a hold lands in its create phase; in the fast samples it lands
  in the unlinks (unlink wait 4.5 us per file, the 14-16 us unlink samples) or the removal.
  Materialization (3 ms at most) and the commit's install (0.1 ms) are not the cause. `ctxcount.py`,
  `split.py` and `timeline.py` in the round's cache directory.
- **Fix 1 (671f52a20): setattr and file rename go through the front end.** A setattr of an
  unstaged inode edits the overlay inode and defers a `Change::Inode`; a rename whose source is
  a regular file (no victim, or a closed one-link regular victim with no pending trim) edits
  both names, both directories and the source in the overlay and defers a `Change::Rename`,
  with the destination bucket's room checked first (`front_rename_room`). Directory sources,
  exchanges, staged directories and open or multi-link victims still settle. Deviation from
  the brief: the fix extends the front end to two more operations rather than changing the
  create path, because the slow group's cause is outside create. Checks: crash full 0 failures
  in 11,113 (516 front renames, 180 front inode edits, from a new `Chmod` op in CORE and two
  cancel cases); the host test `chmod_and_rename_leave_the_deferred_creates_deferred` fails on
  the old code; six kernel builds with 0 warnings; ARM64 stack budgets pass.
- **Fix 2: none.** Deviation from the brief: no second fix commit, because no remaining piece
  was both the largest and removable. The simulator (no log daemon, so it shows the post-fix
  shape) has a tail of its own on main and on fix 1 alike: 2-3 of 24 samples at 20-35 us,
  where the checkpoint after the previous sample's directory removal (which settled its
  unlinks) is still in flight when the creates start, so the list reaches FRONT_MAX and creates
  wait about 120 ms for its publication. Raising FRONT_MAX to 4 times the request (request kept
  at 8,192) did not remove it: 3 of 24 samples stayed slow, now waiting on space-reservation
  pressure (a create's declined grant settles and waits 208 ms) or in write admission (205 ms).
  Reverted. The per-file pieces of the fast samples on the rig (create.operation 2.52 us:
  namespace 1.02 with the node's five allocations 0.59, finish 0.74, check 0.39; write 2.12:
  pages 0.75, reservation 0.48) are each below 0.8 us and spread, as DEV-305 found; the
  descriptor, namei and path-cache share is the VFS lane's.
- **Rig check 4** (`rig-check-4.md`, sitting a, 09:52 ET, origin/main 52a797650 against
  fea84c99b). Paired medians [95%]: create 2.575 [1.643, 2.991] -> 1.383 [1.328, 2.941], unlink
  0.970 -> 0.837, stat 1.246 -> 1.248, fsync 0.226 -> 0.156; all 4 no change (intervals
  overlap). Create's slow group of 7-17 us samples (19 of 24 before) is gone apart from 4 samples
  at 7.5-9.0 us; what keeps create's interval open is the checkpoint-overlap tail, 4 of 24 after
  samples at 18-27 us with a checkpoint writing (93-677 device writes) during the creates, 3 of
  them in one round. No ready PR; fix 1 stays on #3594. Next: attribute that tail (which
  checkpoint it is, what it writes, and why its write runs inside the next sample's creates).

## DEV-307 round (2026-12-08)

Brief: DEV-307(4), attribute and fix create's checkpoint-overlap tail, then measure fix 1 and the
tail's fix with 5 pairs (`rig-check-5.md`), and carve both if create moves.

- **Merges.** origin/main 82d108368 (#3622) as edcb5a52f; origin/main 45e2dd5f9 (#3626, the
  DEV-307(7) minors) as 08c0baf2c. Both clean.
- **Simulator fault first** (df5b0994b). A foreground parked on a lock got its turn back only at
  the worker's next device call, so a create that met the freeze hold waited out the whole
  preparation (about 126 ms) as mount-lock wait. My DEV-306 note that the tail is "creates wait
  about 120 ms for FRONT_MAX's publication" was right about the wait, but some of the samples it
  was read from were this fault. Fixed by handing the turn over at the worker's next event once
  it holds no lock (a Release is observed before the unlock).
- **Attribution** (rc5 cache: `diag_wait.py`, `diag_full.py`, `diag_site.py`, `diag_grant.py`,
  `tl.py`, `tailkeys.py`). The tail's create wait is `front_await_freeze`: FRONT_MAX reached
  (each file is a create and the write's inode edit, so 10,000 files are 20,000 changes) while a
  small generation (837-6,148 changes) publishes. That generation was frozen at N's install
  because `finish_metadata`'s `open_grants_due` had raised the request: bbench's rmdir of the
  sample directory, made while N (about 16,000 changes) was frozen, settled N's list onto the
  scratch fork and was charged the fork's whole debt, 72 blocks for each of N's changes (the
  fork's per-orphan estimate), 591,000-1,575,000 blocks against a trigger of about 970,000.
  Journal space, the allocator and the mount lock are not it (no journal request site fired, no
  refusal, lock waits as in the fast samples).
- **Fix 2** (2d79e13c5). The debt N's list adds to the fork counts as reserved and as N's
  (`front_frozen_reserved`) until N's changes land. Host test
  `a_tree_edit_is_not_charged_the_frozen_front_lists_debt` fails on the old code (the rmdir is
  refused space and waits for N's paused publication; 20 s watchdog) and passes on the fix.
  Simulator, 4 alternating pairs of rig-shaped sittings: tails 13/96 -> 0/96, checkpoints per
  sample 1.52 -> 1.07.
- **Not taken.** Merging a file's inode edits into its deferred create would halve the list's
  growth (FRONT_MAX would hold 16,384 files rather than 8,192), but with fix 2 the list no
  longer reaches FRONT_MAX in the simulator, so it is not this round's fix.
- **Rig check 5** (`rig-check-5.md`, sitting a, 13:14 ET, origin/main 45e2dd5f9 against
  dbbabb4c8, 5 pairs). Paired medians [95%]: create 2.428 [1.859, 3.035] -> 1.410 [1.327,
  1.590], moved down; unlink 0.984 [0.924, 1.094] -> 0.816 [0.776, 0.889], moved down; stat
  1.285 -> 1.245 and fsync 0.240 -> 0.217, no change. The rig's tail remains: 7 of 40 after
  samples above 15 us (two shapes: 527-678 device writes at 20-28 us, about 95 writes at 16-18
  us). Fix 2's over-charge was the simulator's whole tail and is not the rig's; that tail is
  the next attribution, with a profile sitting at this head.
- **Stack check on main.** `tests/arm64_breenfs_boot_stack_test.py` fails at main 45e2dd5f9
  (and at this branch's merge) with no direct-call path from `reclaim_orphans` to
  `PreparedCommit::write_direct`; it passed at c5953c12c. Filed as #3627; the three budgets it
  checks before that pass.
- **Carve 3.** `fs/breenfs-front-3-20261208` from origin/main 45e2dd5f9: fix 1, the simulator
  fix and fix 2 cherry-picked, with rig-check-4.md, rig-check-5.md and this file.

## DEV-308(3) round (2026-12-08)

- **Merge of origin/main (#3625, getdents64 lends names).** One textual conflict, in
  `frozen_generation.rs`, where both sides added tests (both kept). Two semantic joins:
  `front_rename`'s `set_name` calls take #3625's mode argument (the destination name carries
  the renamed file's type bits), and `BreenFs::front_rename` bumps `metadata_edits` as #3625
  made the front end's create and unlink do, so a readdir reply spanning passes sees a
  front-end rename. A front-end setattr changes no type bits and no name, so it needs no bump.
- **Review Minor confirmed and fixed (fix 3).** Host test
  `the_next_generation_holds_grants_for_a_node_the_frozen_list_copied`: after N lands, N+1
  (an rmdir that shared directory 2's path with N's front unlinks) held 8 blocks of grants for
  a debt of 12. The rmdir took `reserve_metadata` (no replay bounds), so its grant settled to
  what it added on the fork, where N's list had already copied the shared nodes. A net FREE
  count does not show it (N+1's install returns more blocks than it takes, from N's reclaimed
  orphans). `front_landed` now runs after the view swap and charges the landed debt's
  shortfall, up to N's share, as a grant; refused, the next admission collects it. After: 12,
  12, 12.
- **Review Nit.** The simulator's lock-park flags are `Engine` fields under the baton rather
  than process-wide atomics. Deviation from the brief, in one sentence: not thread-locals,
  because the foreground sets the park flag and the worker reads it.
- **Checks at 2a7f9bf29.** breenfs-host-tests 511 passed, 0 failed; vfs-host-tests 727, 0;
  crash full 0 failures in 11,113 (516 front renames, 180 front inode edits); six kernel
  builds 0 warnings; the stack check's three budgets pass (52,032, 17,344, 60,224 bytes)
  before its #3627 failure. No rig run: the resolution combines, and rig check 5 stands.

## DEV-308(3) round, rig check 6 (2026-12-08)

Brief: attribute the rig's remaining create tail with the profile kernel, fix its largest cause,
and measure the fix with 5 pairs (`rig-check-6.md`).

- **Instrument** (59111efc3, 1618bd602, 099d464f8): wait-site phases (`wait-front-full`,
  `wait-space`, `wait-release-busy`, `wait-dirty`) and a `freezes` line of freeze reasons in
  `/proc/breenix/fs-mutation-costs`, profile kernels only. As fields of `Costs` they grew
  `mount_recovered`'s ARM64 boot-stack frame by 2.7 KB and the profile kernel's root mount hung
  (profile sitting a); as statics built under `cfg(test)` too, they summed over the test
  process's mounts and failed a vfs host test's report comparison, so they are profile-only.
- **Attribution** (rc6 cache: `tail6r.py`, `attr6.sh`). The sampling profile sitting (b) formed
  no tail (0 of 40 above 15 us). Sitting c, rig check 5's paired flow on a scratch
  profile-feature kernel without sampling: 8 of 40 small-files samples at 20.1-31.2 us, and in
  each `create.wait-space` holds 53-106% of the excess; `wait-front-full` 0-23%; the mount lock,
  dirty throttle and page allocation about 0. My prediction (at least 70% `wait-front-full`) was
  wrong. Refusal receipts: free 1,914,323 blocks, frozen grants 1,901,143.
- **Cause.** bbench's rmdir settles the open generation's own front list onto N+1's scratch
  fork, which prices each unlink's orphan at the uncapped per-orphan estimate (72 blocks at
  level one); `reserve_namespace` charged the rmdir that rise (903,768-1,018,676 blocks a grant
  in the simulator). Fix 2 had covered only the frozen list's rise. The simulator has the cause,
  but in its one-round sitting no generation held enough grants to refuse a create (largest
  per-sample charge 1.25 M blocks against 1.95 M free); not recalibrated.
- **Fix 4** (e4e78272b). The open list's rise on a fork joins the fork's share
  (`fork_reserved`); `front_landed` prices the landed debt with the orphan walk (the settled
  estimate if that read is refused) and charges the shortfall up to the share. Host test
  `a_tree_edit_is_not_charged_the_fork_price_of_the_open_lists_unlinks` fails without the
  credit (the rmdir waits for N, 20 s watchdog) and without the walk (3,976 blocks of grants
  for a settled debt of 147,728).
- **Checks at 099d464f8.** breenfs-host-tests 514 passed, 0 failed; vfs-host-tests 731, 0;
  crash full 0 failures in 11,113, ENOSPC and faults 0; six kernel builds 0 warnings; the
  stack check passes (#3627's fix is on main).
- **Rig check 6** (sitting d, 15:34 ET, origin/main ac99988ff against 099d464f8, 5 pairs).
  Paired medians [95%]: create 1.410 [1.332, 1.662] -> 1.327 [1.274, 1.683], unlink 0.911 ->
  0.804, stat 1.287 -> 1.229, fsync 0.227 -> 0.312; all 4 no change. Creates above 15 us: 6
  of 40 before (24.7-25.6 us with about 680 device writes), 0 of 40 after (slowest 8.38 us).
  The tail is gone but a round's median does not see it, so the PR is a draft. Left: a 6.8-15
  us group (10 of 40 after, 5 before) with no checkpoint write in the sample, not attributed.
- **DEV-309(4).** Fix 4 was built to move the tail, so the tail count (6 of 40 above 15 us before, 0 of 40 after) is its proof: origin/main
  (#3632) merged in without conflicts and the PR marked ready for an independent review of the
  space accounting and ENOSPC. Next: attribute the 6.8-15 us group, which now sets create's
  median.
- **Replay room for a long open list (found by fix 4's host test).** The default host run
  (debug assertions on) failed `a_tree_edit_is_not_charged_the_fork_price_of_the_open_lists_unlinks`
  at `ReplayLog::make_room`'s one-page assertion: `OpenFiles::front_materialize` asked for room
  for the whole open list (1,025 unlinks) while N was frozen. In a release kernel the records
  past the first page were pushed without a reservation, so a refused page allocation there
  panicked instead of refusing before the view changed (E1-15). The settle now reserves and
  applies a page at a time. The merge of main did not touch these lines.

## DEV-312(3) round, the commit worker's pipeline (2026-12-08)

Brief: the commit worker overlaps its device writes with its own CPU work, with several
virtio-blk requests outstanding, keeping the order of data writes, journal commit and FLUSH
that crash consistency requires. Measurements in `rig-check-9.md`. Lane `fs/breenfs-pipeline-20261208`.

- **Item 0 (#3639's review Minor).** `write_checkpoint_filled` took a fill over
  `MaybeUninit<u8>` and set the run's length whether or not the fill wrote it. The fill is now
  a `format::RunFill`: it accepts the next bytes only when its closure hands them back as
  `&mut [u8]` at the same address and length, and `finish` zeroes what no fill reached, so safe
  code cannot expose an unwritten byte. `Block::try_fill_no_reclaim` checks the same way and
  zeroes the block otherwise; `GenFrame::copy_to_uninit` returns the bytes it copied.

### What the worker does today (main bc5ec8f74)

A publication of frozen generation N runs on the worker (or a foreground driving a pass):

1. `prepare_attempt`: front-end replay, touches, then `drain_dirty`, which stages each dirty run
   of each file in place (`stage_runs_shared` -> `write_checkpoint_filled` -> `place_extent`):
   the CRC of each block, a data run allocated from FREE, the run kept in `Files::data` under
   its address. Then reap and trim, and `prepare_settled_files` encodes the trees.
2. `write_and_install` -> `PreparedCommit::write_cached`: node encodings staged in the buffer
   cache; each data run written by `write_uncached`, which returns only when the device has
   completed it (the MMIO driver keeps at most one call's chains, 2 for a 1 MiB run, in
   flight); the cache's staged nodes submitted and waited for; FLUSH; both superblock copies;
   FLUSH; install.

So the device is idle for the whole drain and preparation (rig check 8: drain 104-154 ms and
prepare-files 61-67 ms per GiB) and the CPU is idle for the device phase (147-368 ms per GiB),
and between two runs the device's queue empties.

### The change

Data writes are started as soon as their bytes and their address are final, and are waited for
once, just before the data FLUSH:

- the drain starts each run of at least `RUN_BYTES` (64 KiB) right after `place_extent` places
  it (the run's chains are copied into the driver's DMA buffers at submission, so the staged run
  is not borrowed by the device). Shorter runs stay with `write_cached`, which joins adjacent
  short runs into one request up to `RUN_BYTES`, as main does; starting them one by one made 64
  requests of 5 joined ones in `a_commit_joins_adjacent_small_files_into_one_request_per_run`;
- `write_cached` starts any data run the drain did not (a run whose staged bytes changed after
  the drain, or a run of a path that was not drained), then the node writes as before;
- a bounded stream keeps at most 8 chains (4 MiB with the rig's 512 KiB chains) outstanding per
  publication. A full stream waits for its oldest chain, so the device queue stays non-empty
  while the drain copies and checksums the next runs, and half of the driver's 16 chain slots
  stay free for foreground requests (a journal fsync must not wait behind a checkpoint's
  whole queue);
- the next generation is not prepared while N's writes run: N+1 takes FREE blocks only after N
  installs (DEV-299(3b)), so preparing it early would need a second allocation domain, which is
  beyond the brief.

### Ordering argument (written before the code)

What crash consistency needs, from the design (2.x and 3.7): (a) a superblock naming N is
written only after each block N references is on stable media; (b) N does not overwrite a block
that the durable superblock N-1, or a journal record recovery may replay onto N-1, can reach;
(c) the journal's commit record and its FLUSH order an fsync's records before its
acknowledgement, independently of checkpoints.

- (a) holds unchanged. Each data write of N, early or late, is started before `write_cached`
  issues the data FLUSH, and the stream is drained (each chain completed and its status
  checked) before that FLUSH is submitted (`WriteStream::finish` in `write_streamed`); the
  driver's flush admission also waits for each started write's range, which is released only
  once the device has returned that chain. The superblock writes follow the FLUSH's
  completion, as before, and the second FLUSH follows them. A failed early write fails the publication at the drain point,
  before any superblock, as a failed write in `write_cached` does today.
- (b) holds because an early write targets only blocks `allocate_data_run` handed to N's
  transaction: FREE in durable N-1, not reusable from a live view until G+2, and outside
  the JOURNAL region, which is a fixed extent outside FREE. A crash at any point before N's
  superblock is durable therefore leaves N-1's tree and the journal unchanged; the early writes
  only fill unreferenced blocks. A preparation that is refused after starting writes (memory,
  space) finishes its stream, waiting for each chain, before it parks or abandons N, so a retried
  preparation does not race its own earlier writes to a reused address.
- (c) is untouched: the journal path issues its own writes and FLUSH through the same driver,
  and a FLUSH is admitted only after each earlier write's range is released, including a
  checkpoint's early ones, so a journal FLUSH still covers the writes completed before it.
- Readers: an early write lands before `retire_overwritten` stamps the decoded-node cache. No
  live view reaches those addresses (G+2), so no reader refills a node from them; the cache's
  stale clean buffers in the range are removed when the write starts, as `write_uncached` does.

What changes for the device: the driver lets a write's range and chain stay outstanding after
its call returns. Its range is released when the device has completed the chain, by whichever
thread next waits for admission (a flush or an overlapping request) or by its owner, so a flush
waits for the device, not for the owner's CPU work, and the owner does not wait for an admission
that waits for its own chains.

### How it is built

- `BlockDevice::start_write` / `finish_write` / `max_started_write_bytes` (block/mod.rs): the
  default writes synchronously, returns no ticket and reports 0 started bytes. On such a
  device the stream starts no write during the drain and writes each run as main does, a write
  window per `write_uncached` call, so the driver's own window keeps its chains in flight
  (the host test `fsync_drains_the_pooled_write_window_before_both_publication_flushes` pins
  that call shape). The MMIO wrapper reports one chain, the simulator's disk its chain size. The MMIO
  driver's `start_write` admits the range, copies the chain into its DMA storage, records
  `(slot, range)` in a per-device table of 8 started writes, then publishes the chain; its token
  carries `STARTED_WRITE_TOKEN`, so the interrupt's drain wakes range waiters when such a chain
  returns. `attempt()` first releases the range of each recorded chain the engine reports
  `Done`; a `Lost` chain (stopped queue) keeps its range, as `stop_device` does. A caller that
  cannot sleep, or a full table, falls back to the synchronous write.
- `BufferCache::start_uncached` / `finish_uncached` keep `write_uncached`'s admission and its
  removal of stale clean buffers; the write counts as pending until finished.
- `commit::WriteStream` holds at most `STREAM_CHAINS` (8) tickets, waits for the oldest when
  full, remembers each run it started (address, staged bytes) so `write_streamed` skips it, and
  its `Drop` finishes each ticket it still holds. The skip matches address, buffer address and
  length; that cannot alias a different run, because a transaction hands an address out once
  (a release is quarantined to PENDING until G+2, design 2.5). `Files::record_placed` collects
  the addresses `place_extent` places during `drain_dirty`, and the drain starts each one after
  its `write_checkpoint_filled` returns.
- Simulator: `Disk::start_write` books the device asynchronously from the submission time (the
  caller pays the copy at `GUEST_MEMCPY_NS_PER_MIB`) and the crash track records the write at
  submission, so a crash cut can fall between a started write and its completion.
  `BREENFS_SIM_ASYNC_WRITES=0` restores the synchronous model.

### Simulator before the kernel

Sequential profile with direct staging, 3 alternating pairs on the calibrated root image,
main bc5ec8f74 against this head: row 0.561/0.552/0.572 s/GiB against 0.379/0.387/0.387;
publication 519 against 339 ms per GiB; write wait 240 against 93 ms; final fsync wait 90
against 54 ms. Crash corpus `crash --set full` with started writes on: 11113 checks, 0 failed, before
and after the two corrections above (rc9 `sim/crash-full-head.txt` and
`sim/crash-full-head2.txt`, outside the repository).

Rig check 9 (`rig-check-9.md`, 6 pairs): disk.sequential-write 1.096 [1.054, 1.136] before and
0.984 [0.948, 1.050] after, moved down; sequential-read, fsync and create no change. The
Breenix side's median fell about 9%, short of the simulator's third.

## Design item: land a frozen generation once (design 6.1, DEV-325(2), built under DEV-328(2))

Rig check 14 (`rig-check-14.md`) found a cost in the install and replay protocol of design
6.1. It is the next design item.

**What happens.** A checkpoint of generation N installs N and wakes N's sync receipts
(`finish_publication`). When N+1 logged records while N was frozen, the commit worker then
replays them onto N's next view without the mount lock and swaps that view in
(`replay_off_lock`). Until the swap, the open view is N+1's scratch fork, which lacks N's
front-end list (`front_in_flight`). A foreground call that settles the front end in that window
applies N's whole frozen list to the scratch fork (`front_apply_frozen`), although N's next
view already holds it, and the swap then throws that work away with the fork.

**What it costs, measured.**

- In the walk fixture, the sync freezes 10,000 plain creates. In sitting a's profile boot,
  5 of 8 teardowns replayed 10,002 creates in the foreground as 10,002 one-create batches,
  about 42 ms with apply, and waited 98-102 ms for the mount lock; the 3 fast ones waited
  26-28 ms. Fix 3 made that replay batches.
- In sitting b, after fix 3, 7 of 24 teardowns still applied the list, at 95.7-101.1 ms;
  rig-check-14 estimates the list at about 25 ms of that. In the other 17 samples the walk
  ran beside the landing and took 3.1-3.8 ms against 1.0-1.2 ms.
- Sync returns before the swap. Round c's instrument therefore syncs the walk fixture twice
  (RIG.md, disk.walk). Whether a quiescence row's own final sync leaves a landing outside its
  timer depends on whether the next generation logged records while the last one was frozen.
  This round did not measure that for small-files-sync or walk-teardown.

**What the change would save.** One application of each frozen list instead of two whenever a
foreground settle lands between install and swap: for a 10,000-create list, about 25 ms of
foreground time, by sitting b's split. It also ends the window in which readers run beside the
worker's landing (the walk's 2 ms in sitting b). Candidate shapes, to be chosen from a reading
of the worker's swap and wake-ups, with the simulator's crash set before any boot:

1. A settle that finds the replay is the worker's (`replay_away`) and N's list is unapplied
   waits for the swap's wake, as a `ReleaseViewBusy` caller does, rather than applying the
   list to the fork.
2. When N+1's record at install is at most `REPLAY_TAIL` records, the install applies it
   under its own hold and swaps at once, so a record of that size opens no window.
3. Sync's receipt wakes at the swap rather than at install, so sync(2) means the generation
   is landed as well as durable.

Shape 1 keeps the worker's replay off the lock and removes the duplicate. Shape 3 changes what
a sync waits for and needs its own measurement on the fsync row.

### Choice: shape 1 (DEV-328(2))

From a reading of the install (`finish_publication`'s completion), `commit_generation_attempt`,
`replay_off_lock`, `swap_replayed`, `front_apply_frozen` and the wake-ups:

- The worker runs `replay_off_lock` as soon as `finish_publication` returns, in the same pass. What
  lies between the install's hold and the replay is the receipts' wake, the release of N's grants,
  the adoption of N's cache pages and decodings, and `wake_all`. By code reading those steps take
  the grant ledger's and the decoding cache's own locks, and the replay takes the mount lock,
  which a waiting settle has dropped. The swap (`swap_replayed`) wakes the waiters after the
  hold that applied the last record. A settle reads the waiters' epoch under the mount lock
  before it drops it, so a swap after that read moves the epoch it waits on.
- What a settle waits for is the replay of N+1's record, which is what N+1 logged while N was
  frozen: 2 records in the walk fixture's fast teardowns (rig-check-14, sitting a). The list it
  would otherwise apply is N's whole deferred list, 10,000 creates in the walk fixture. The
  wait is therefore the worker's post-install tail plus the replay of that record, against
  about 25 ms of foreground replay into a fork the swap discards.
- Shape 2 (apply a record of at most `REPLAY_TAIL` in the install's hold) closes the window
  only when N+1's record is short, adds that replay to the install's hold, and leaves the
  duplicate wherever the record is longer. Shape 3 (sync wakes at the swap) changes sync(2)'s
  meaning, adds the replay to a sync's wait whether or not a settle meets the window, and does not
  cover a settle after a background checkpoint's install, which no sync waits for.

So the settle waits (`MountState::landing_away`, `BreenFs::front_settled`): when the worker holds
N+1's replay (`replay_away`), the replay is pending, N's list was installed with it
(`front_installed`) and is not yet applied to the open view, it drops the lock, waits for the
next wake and checks again. Two exceptions keep it from waiting on something that may not come:

- A replay a refusal parked (`memory_wait` set) runs again only at a later worker pass, which the
  freeze loop skips while a reader holds publication (`publication_held`) or a sync retains its
  generation. A settle that finds the replay parked applies the list to the fork, as before.
  `replay_off_lock` wakes the waiters when it parks, so a settle already waiting takes that path.
- A D8 funded mount keeps the holders' shares (`replay_away` is false there), unchanged.

A settle during N's frozen window, before the install, still applies N's list to the fork: the
fork is the only view the foreground has until N installs, and waiting there would wait for N's
writes and flushes. The counters tell the two apart (`front::counters::FROZEN_EARLY`,
`FROZEN_LANDING`; profile slots `fm.frozen.early`, `fm.frozen.landing`, `fm.landing.wait`).

**Simulator case** (`breenfs-sim land-once`, three walk fixtures of 2,000 files on a fresh
volume): the worker freezes the fixture's creates in the background; while N is frozen a read of
a landed file stamps a touch, which `apply_touches` logs in N+1 (4 records); an rmdir then runs
between N's install and the replay's swap. The serial engine gives the worker's off-lock replay
its whole turn once the foreground's clock has passed it, so the case holds the window open with
`ReplayMode::Deferred` (the worker leaves the replay to its next pass, which the install's wake
schedules). Deviation from the brief: the rmdir is an empty directory's, made before the freeze,
rather than bbench's remove_all, whose unlinks wake the worker (orphans) before its first rmdir in
the engine. On the instrument commit (main's behaviour) 3 of 3 rounds applied each list twice
(checkpoint 1, foreground landing 1); with shape 1, 3 of 3 applied it once and waited once.

### Result (DEV-328(2), sitting a, 9 December 12:04-12:07 ET)

One hold of the sitting lock. Before is origin/main c74a9a8de in its own tree with its own
build-breenix; after is 9d9abb846's kernel staged on that tree's image and probes. Each half is one
paired run with its own Linux guest, cases walk, small-files and fsync, 6 pairs of round size 4 (24
samples a guest). Deviation from the brief's 3 pairs: 6 pairs, the count DEV-328 names. Paired
medians (Breenix over Linux) with the rig's 95% bootstrap intervals (`geomean.py --before`):

| Row | before | after | verdict |
| --- | ---: | ---: | --- |
| disk.walk-teardown | 2.168 [2.048, 2.302] | 2.320 [2.150, 2.626] | no change |
| disk.small-files-sync | 1.484 [1.217, 1.970] | 1.750 [1.280, 1.952] | no change |
| disk.walk | 0.736 [0.704, 0.748] | 0.759 [0.717, 0.848] | no change |
| disk.fsync | 0.287 [0.233, 0.362] | 0.281 [0.245, 0.378] | no change |
| disk.create | 1.198 [1.176, 1.215] | 1.230 [1.188, 1.331] | no change |
| disk.unlink | 0.742 [0.720, 0.775] | 0.759 [0.734, 0.839] | no change |

Breenix samples per half, min / first quartile / median / third quartile / max of 24:

| Row | before | after |
| --- | --- | --- |
| disk.walk-teardown, ms | 65.8 / 68.3 / 70.7 / 73.4 / 84.8 | 64.5 / 68.3 / 70.8 / 82.2 / 89.2 |
| disk.small-files-sync, ms | 88.6 / 102 / 120 / 155 / 198 | 80.4 / 90.6 / 129 / 192 / 224 |
| disk.walk, ms | 0.784 / 0.857 / 0.896 / 0.932 / 0.982 | 0.806 / 0.854 / 0.877 / 1.01 / 1.06 |
| disk.fsync, us a call | 83.6 / 92.5 / 96.7 / 123 / 216 | 81.0 / 85.0 / 107 / 129 / 148 |
| disk.create, ms | 47.6 / 50.1 / 51.3 / 52.4 / 54.9 | 46.8 / 49.4 / 54.0 / 60.0 / 62.6 |
| disk.unlink, ms | 19.7 / 21.0 / 21.4 / 22.0 / 23.6 | 19.4 / 21.3 / 23.1 / 26.0 / 28.1 |

The after half's walk-teardown, create and unlink samples split into two clusters (the lower one
matches the before half; the upper 11 of 24 sit 10-20% higher), and its round ratios climb
through the sitting (walk-teardown 2.02 to 2.83, create 1.19 to 1.37). The profile below finds no
landing wait in any timed window, so the change's only work in those windows is the settle's
`landing_away` test; this sitting does not attribute the upper cluster. The intervals overlap and
the rows read "no change".

**Frozen-list applications on the profile kernel.** Profile boots in the same hold, walk and
small-files, 8 samples a case, each half's kernel staged on main's image. The before half is the
instrument commit ebc57a187 (main with the counters and slots, no behaviour change), since main
itself has no counters. Counts summed over the 8 timed windows of each case:

| Half | fm.frozen.early | fm.frozen.landing | fm.landing.wait |
| --- | ---: | ---: | ---: |
| instrument (main), walk | 1 | 0 | 0 |
| instrument (main), small-files | 0 | 0 | 0 |
| head, walk | 3 | 0 | 0 |
| head, small-files | 0 | 0 | 0 |

No timed window on either half applied a list in the landing window, so in these windows main
never applied a list twice and the head never waited. The duplicate application this item removes
is shown by the simulator case (3 of 3 rounds twice on the instrument commit, 3 of 3 once on the
head), not by the rig's windows; the profile counts only timed windows, not the setup between
them. The settle's change therefore has no foreground cost to remove from these rows, and the table
agrees.

## DEV-329(2): walk-teardown attribution, and an unlink that deletes in place

### Attribution on main 72a7e5d2a (9 December, 13:18-13:19 ET)

One boot of main's profile kernel with the phase probe, in one hold of the sitting lock: 3 warm-up
rounds of each case, then 14 captures each of walk's teardown (the 10,000 unlinks, 100 rmdirs and
the sync) and of the small-files row (create, stat, unlink, sync). Each capture starts and stops the
profiler around the phase and reads `/proc/breenix/fs-mutation-costs` and the work counters on both
sides. Medians of the 14:

| walk teardown part | main, ms | head 696fa51ca, ms |
| --- | ---: | ---: |
| wall (the row's sample) | 82.2 | 58.7 |
| busy CPU in the window | 79.0 | 58.5 |
| unlinkat syscalls (files and directories) | 59.4 | 54.1 |
| file unlinks (front end, `unl.walk`) | 20.9 | 21.2 |
| rmdirs (`rmd.remove`) | 29.9 | 23.8 |
| of which the settle of deferred unlinks (`fm.total`) | 27.0 | 21.5 |
| replayed unlink edits (`dr.unl.edits`, 200 batches) | 50,000 | 40,000 |
| the final sync | 21.4 | 1.5 |
| of which orphan reclaim (`ck.orphans`, 10,000 orphans on main) | 9.0 | 0.0 |
| of which node writes, node wait, data flush | 2.5 + 5.1 + 3.4 | 0.1 + 0.3 + 0.4 |
| foreground mount-lock wait | 1.0 | 0.4 |
| allocator functions, sampled | 9.1 | 5.5 |

Linux's own teardown in the same paired sitting has a median of 32.9 ms (24 samples). On main the
Breenix-only costs are the settle of the deferred unlinks inside the rmdirs (27 ms) and the sync's
checkpoint, which reclaims the 10,000 orphans those unlinks queued and writes their deletions (21
ms).

The settle's sampled functions on main: memcpy 23%, `Files::search` 11%, `btree::search` 10%,
`leaf_group` 9%, memcmp 6%, `__rust_alloc` 6%, `change_leaf` 5%. Allocator functions are 12% of the
teardown's busy CPU. `checkpoint::allocate` takes the ROUTING lock only while a funded D8 checkpoint
is active; on main `DEFERRED_ADMISSION` is false and no funded checkpoint runs, so it is one atomic
load, 1.8% of kernel samples. It is not the global lock fork-exec's lane saw.

**small-files-sync on main.** The 14 captures fall in three groups: 6 at 111-122 ms whose
checkpoints replayed at most 207 unlinks, 3 at 130-149 ms, and 5 at 183-264 ms with 3 checkpoints
that moved 17,800-20,000 changes and replayed 7,800-10,000 creates and as many unlinks in the worker
(orphan reclaim 12-17 ms of those). 36 of the 36 checkpoints in these windows are `requested`, 0 of
36 a full front end (`front_request`). The slow captures hold syscalls of other processes inside the
window: mkdirat, linkat, renameat, fchmod, fchown and up to 7 fsyncs, opens of `/var/log/*.log`, the
service-log appender (`libbreenix::service_logs`) of blogd and bsshd. Those are tree operations the
front end does not take and journalled fsyncs, and a checkpoint they bring forward in the middle of
the burst settles the front end, after which an unlink no longer cancels its create. This lane does
not change that path; the request site inside the burst is not pinned to one setter.

**DEV-328(2)'s climbing samples.** In DEV-328's after half the Linux guest climbed with Breenix: at
pair 4 Linux's teardown went from 30 to 34.5 ms and its create from 41 to 47 ms while Breenix's
teardown went from 68 to 82 ms. The 21-pair headline sitting on main does not climb (Breenix
teardown 83-97 ms with rounds 11, 12 and 21 high on both guests), nor does DEV-328's before half,
nor do the 14 teardown captures of either attribution boot here (main 78-91 ms, head 56-61 ms in no
order). Heap live bytes stay at 101 MB through each boot. Slab objects grow in steps of about 23,000
(317,000 to 388,000 over main's 14 captures) without a matching heap or wall-time rise. The climb is
the host's, not state a sitting grows.

### The change

An unlink that drops a file's last link queued an ORPHAN item and a Files orphan, and the next
checkpoint searched that item, read the inode and its items again and deleted them in a batch
(`reclaim_orphans`). For a file that is closed, has no pending trim and holds no EXTENT item, that
deletion frees no data, so `Files::delete_closed_file` deletes the file's items (at most
`DIRECT_DELETE` = 4: INODE, INLINE, XATTR) in the unlink's own staged edits, as rmdir's
`delete_inode` deletes a directory's. Walk's empty files take this path, so each settled unlink
makes 4 edits instead of 5 and leaves the checkpoint no orphan to reclaim. Kept on the ORPHAN path:

- an open file, whose deletion waits for its last close and is priced then (DEV-261(3));
- a file with an EXTENT item or a pending trim, whose data the checkpoint frees;
- any unlink on N+1's scratch fork: its unlinks replay on N's installed trees, where N's drain can
  have given the file EXTENT items, so the scratch prices the orphan (#3586 review; the host test
  `scratch_unlink_prices_the_cleanup_of_the_installed_trees` failed until this case was added).

A file deleted this way has no inode, so `Files::inode` returns ENOENT for it exactly as it did for
a closed orphan, and the drain skips its dirty pages as before. A tree hands out inode numbers from
its `next_inode`, which only grows, so the deleted number does not return to a new file.

**Check first.** `rmdir_settles_front_end_unlinks_in_leaf_batches` (300 front-end unlinks settled by
an rmdir) now requires no item of any file and no orphan after the settle, and no orphan visit at
the checkpoint. On main's ops.rs it fails with 300 files left and 300 orphans; on the head it
passes, with 20 tree walks for the settle instead of 26. The tests whose subject is queued orphan
cleanup (`orphan_cleanup_bound`, `orphan_growth`, the fsync orphan-backlog test) now give their
files a data block so they still queue orphans. `d2_publication`'s generation-3 image hash is the
new layout's (generation 3 removes 96 closed symlinks); its recovery check runs as before.

**Simulator before the rig.** The same rig root image, 3 rounds of 4 samples a case on each tree:
walk teardown 73.9 ms (median of 12) on main and 54.4 on the head; small-files sync 10.8 and 11.0;
walk 2.19 and 2.23. Full crash set on the head: 11,113 checks, 0 failures.

### Result (9 December, sitting a, 13:57-14:02 ET)

One hold of the sitting lock. Before is origin/main 72a7e5d2a in its own tree with its own
build-breenix; after is 696fa51ca's kernel staged on that tree's image and probes. Each half is one
paired run with its own Linux guest, cases walk, small-files and fsync, 6 pairs of round size 4 (24
samples a guest). Deviation from the brief's 3 pairs in the rig's paired mode: 6 pairs, the count
its item 3 names. Paired medians (Breenix over Linux) with the rig's 95% bootstrap intervals
(`geomean.py --before`):

| Row | before | after | verdict |
| --- | ---: | ---: | --- |
| disk.walk-teardown | 2.406 [2.349, 2.852] | 1.422 [1.282, 1.480] | moved down |
| disk.small-files-sync | 1.726 [1.238, 2.136] | 1.454 [1.157, 1.673] | no change |
| disk.walk | 0.768 [0.746, 0.777] | 0.746 [0.725, 0.771] | no change |
| disk.fsync | 0.298 [0.257, 0.337] | 0.263 [0.246, 0.292] | no change |
| disk.create | 1.260 [1.186, 1.287] | 1.213 [1.197, 1.252] | no change |
| disk.unlink | 0.775 [0.743, 0.828] | 0.741 [0.721, 0.784] | no change |

Breenix samples per half, min / first quartile / median / third quartile / max of 24:

| Row | before | after |
| --- | --- | --- |
| disk.walk-teardown, ms | 67.0 / 75.2 / 78.9 / 81.0 / 131 | 45.6 / 46.8 / 47.4 / 48.3 / 49.7 |
| disk.small-files-sync, ms | 89.8 / 105 / 164 / 180 / 212 | 91.2 / 97.0 / 115 / 160 / 209 |
| disk.walk, ms | 0.855 / 0.916 / 0.931 / 0.960 / 0.989 | 0.885 / 0.900 / 0.911 / 0.933 / 0.988 |
| disk.fsync, us a call | 89.0 / 109 / 120 / 138 / 163 | 82.0 / 90.5 / 94.7 / 99.3 / 130 |
| disk.create, ms | 49.7 / 53.6 / 55.0 / 56.7 / 59.1 | 51.1 / 53.4 / 53.8 / 55.4 / 79.7 |
| disk.unlink, ms | 21.1 / 23.0 / 23.9 / 24.7 / 29.4 | 21.5 / 22.4 / 22.8 / 24.4 / 29.7 |

Linux's walk-teardown medians are 32.9 ms (before) and 33.5 ms (after). The head's attribution boot
ran in the same hold after the pairs; its column is in the table above. What is left of the
teardown's Breenix-only cost is the rmdirs' settle of the deferred unlinks (21.5 ms), whose sampled
CPU is the replay's B-tree searches and leaf copies, and the front-end unlinks (21 ms).

## DEV-329(3) round, sequential-write (2026-12-09)

Measurements in `rig-check-15.md`. Lane `fs/breenfs-seq-write-20261209`.

- **Attribution** (profile kernel of main 72a7e5d2a, 12 samples, one hold). The writer waits
  93 ms per GiB on the dirty limit, which releases at each install; the worker publishes at
  318 ms per GiB against the writer's own 111 ms. Data writes already overlap the drain
  (`ck.data_wait` 0). The worker's time is the drain (158 ms: two copies, one CRC32C pass, the
  allocator), the data FLUSH (64 ms, the device's, with stalls of 364-384 ms in 3 of 13
  samples) and preparation's data check (70.7 ms), a second CRC32C pass over each data byte.
- **Fix** (65ffd3ca9). Preparation skips the byte pass for a run the drain's `WriteStream`
  started from exactly those bytes: the drain computed its CRCs from them and copied them to
  the device in the same hold. Each run's REF kind, generation and length are still checked,
  and a run the stream did not start is still checksummed. Host test
  `a_checkpoint_checksums_each_started_data_block_once` (4 MiB checksummed once; 8 MiB before).
- **Result.** Publication 318 -> 262 ms per GiB, CRC32C 115 -> 46 ms, dirty wait 93 -> 58 ms.
  Paired, 6 pairs: sequential-write 1.108 [0.995, 1.148] -> 0.918 [0.799, 0.939], moved down;
  sequential-read, fsync and small-files-sync no change. Crash full 0 failures in 11,113.
- **Next.** The drain is now most of the publication: the copy into staging, the driver's copy
  into DMA storage, and `large::deallocate`/`allocate_claimed` (about 49 ms each by samples).

## DEV-330(2): small-files-sync attribution, and a burst another file's fsync does not checkpoint

### Attribution on main 8c85c0f4f (9 December, 15:11 ET)

Instrument commit 20b4dfe32 adds `sf.*` work counters to the profile kernel: one per site that requests a
checkpoint (`sf.rq.*`), one per fsync that falls back to a generation sync (`sf.fsync.gen`) and one per
fallback reason (`sf.fb.*`); it also counts journal entries with their records and blocks, cancelled
unlinks, and unlinks of a create whose record an entry took (`sf.taken`). One boot of that kernel ran
the small-files probe (settle, then 10,000 creates of 128 bytes, stats and unlinks, then `sync`), taking 1
warm-up and 14 captures in one hold of the sitting lock. In 7 of the 14 captures another process's
fsync, the service-log appender of blogd and bsshd, wrote journal entries inside the timed window.
Medians:

| | no foreign entry (7) | foreign entry (7) |
| --- | ---: | ---: |
| wall, ms | 115.2 | 139.7 |
| create / stat / unlink, ms | 61.3 / 13.1 / 28.3 | 64.2 / 13.0 / 29.6 |
| final sync, ms | 12.6 | 32.8 |
| journal entries / records / blocks | 0 / 0 / 0 | 5 / 20,010 / 1,105 |
| cancelled unlinks (of 10,000) | 10,000 | 4,419 |
| unlinks of a create an entry took (`sf.taken`) | 0 | 2,455 |
| T1 requests after an entry (`sf.rq.ring`) | 0 | 4 |
| freezes / changes moved | 2 / 10,100 | 3 / 15,632 |
| checkpoint replay (`ck.replay`), ms | 6.2 | 25.2 |
| fsync syscalls in the window | 0 | 7 |

Each fsync entry takes the whole logical record buffer (design 3.1), and so the foreground's
creates with it. That cost the burst in two ways:

- `front_cancellable` refused to cancel a create whose record an entry had taken, so its unlink became a
  Remove that the checkpoint replayed with the create. Three captures (sync 22.6-32.8 ms) lost
  cancellations this way and no other way.
- One entry held 20,010 to 30,010 of the burst's records, 1,105 to 1,214 of the region's 2,048 blocks.
  That is past T1's half, so T1 asked for a checkpoint in the middle of the burst (4 of 14 captures).
  Its freeze ended the births the later unlinks would cancel. Final sync was 114-116 ms in two of these
  captures (0 cancellations, 3 freezes), 75 ms in one and 17 ms in the fourth.

No fsync fell back to a generation sync (`sf.fsync.gen` 0 in 14 of 14 captures), and the 11 `sf.fb.*` counts were 0 in 14 of 14. The burst's create, stat and
unlink phases cost the same with or without a foreign entry. The difference is the checkpoint the final
sync waits for.

### The change

- **Cancellation survives an entry** (design 7.2). `front_cancellable` no longer requires that the
  create's record be in the buffer. The journal keeps the create, its edits and the unlink's Remove in
  order, so a recovery from any prefix of the entries reaches that prefix's state. A checkpoint that
  applies the `Vanished` change contains the create, its edits and the Remove, so it subsumes them. A refused
  buffer still blocks cancellation, as before.
- **T1 keeps room for one full entry** (design 6). `wants_checkpoint` now asks once fewer than
  `CHECKPOINT_ROOM_BLOCKS` stay free, or at half the region, whichever comes later.
  `CHECKPOINT_ROOM_BLOCKS` is one entry with a full run area and a full inline payload, 576 blocks, so the
  trigger is 1,472 of 2,048 blocks. Deviation from the brief: this changes the T1 trigger parameter (half
  the region before).

**Check first.** `another_files_fsync_leaves_a_burst_of_creates_cancellable` creates three files, fsyncs
another file, unlinks the three and fsyncs again. It requires three `Vanished` changes and no orphans,
and recovers the image after each entry and after the checkpoint. On the instrument commit it fails
(0 of 3 unlinks cancel). `journal_checkpoint_threshold_keeps_room_for_one_full_entry` fails with the old
rule. The simulator's front-cancel case now expects the fsynced create, and the create another file's
fsync logged, to cancel.

**Simulator before the rig** (head 6ab59729b, main's rig root image). Full crash set: 11,113 checks, 0
failures, 11 front-end cancellations. ENOSPC set: 0 failures. Quick rows head then main: create 7.00
and 7.01 ms, unlink 2.83 and 2.82 ms. An earlier run in the other order showed create +60%, which this
order did not repeat, so it is attributed to run order and host load. Its non-timing counters matched
except `front_cancelled` 9 to 11.

### Result (9 December, sitting b, 15:40-15:43 ET)

One hold of the sitting lock. Before is origin/main 8c85c0f4f in its own tree with its own
build-breenix; after is c1904f5f1's kernel staged on that tree's image and probes. Each half is one
paired run with its own Linux guest, cases walk, small-files and fsync, 6 pairs of round size 4 (24
samples a guest). Deviation from the brief's 3 pairs: 6 pairs, the count its item 3 names. Sitting a
ran the before half only (recorded): the after half refused to start because the gate's boot_tests
build had replaced the staged kernel, so the kernel was staged again and both halves ran again as b.
Paired medians (Breenix over Linux) with the rig's 95% bootstrap intervals (`geomean.py --before`):

| Row | before | after | verdict |
| --- | ---: | ---: | --- |
| disk.small-files-sync | 1.779 [1.121, 1.907] | 1.123 [1.078, 1.185] | no change |
| disk.walk-teardown | 1.435 [1.382, 1.517] | 1.482 [1.339, 1.565] | no change |
| disk.walk | 0.720 [0.710, 0.758] | 0.743 [0.726, 0.758] | no change |
| disk.fsync | 0.284 [0.257, 0.319] | 0.257 [0.250, 0.277] | no change |
| disk.create | 1.209 [1.146, 1.232] | 1.201 [1.147, 1.243] | no change |
| disk.stat | 1.027 [0.967, 1.037] | 0.997 [0.919, 1.080] | no change |
| disk.unlink | 0.769 [0.719, 0.782] | 0.722 [0.690, 0.775] | no change |

Breenix samples per half, min / first quartile / median / third quartile / max of 24:

| Row | before | after |
| --- | --- | --- |
| disk.small-files-sync, ms | 80.8 / 95.8 / 136 / 149 / 187 | 81.4 / 84.5 / 85.6 / 89.3 / 152 |
| disk.walk-teardown, ms | 41.2 / 42.1 / 42.6 / 44.0 / 45.9 | 41.6 / 42.7 / 43.6 / 44.7 / 47.0 |
| disk.walk, ms | 0.766 / 0.791 / 0.809 / 0.838 / 0.896 | 0.774 / 0.811 / 0.821 / 0.850 / 0.912 |
| disk.fsync, us a call | 70.2 / 77.3 / 83.3 / 91.0 / 121 | 70.6 / 79.3 / 81.7 / 89.2 / 122 |
| disk.create, ms | 45.6 / 47.8 / 48.7 / 49.6 / 51.3 | 45.0 / 47.5 / 48.5 / 50.0 / 53.5 |
| disk.unlink, ms | 18.6 / 19.6 / 20.4 / 21.2 / 28.9 | 18.8 / 19.3 / 19.6 / 20.9 / 25.2 |

Small-files-sync's round ratios were 1.148, 1.093, 1.959, 1.856, 1.725 and 1.833 before and 1.042 to
1.203 after. The two fast rounds of the before half set its interval's lower bound below the after
half's upper bound, so the row reads "no change". Linux's small-files-sync medians were 76.0 ms
(before) and 76.6 ms (after).

**Attribution after** (head c1904f5f1's profile kernel, 14 captures after 1 warm-up, 15:42-15:43 ET in
the same hold). In 9 of 14 captures a service fsync wrote entries in the window, against 7 of 14 on
main. Medians:

| | main, foreign entry (7) | head, foreign entry (9) | head, no foreign entry (5) |
| --- | ---: | ---: | ---: |
| wall, ms | 139.7 | 117.1 | 113.2 |
| final sync, ms | 32.8 | 12.8 | 12.5 |
| cancelled unlinks (of 10,000) | 4,419 | 10,000 | 10,000 |
| unlinks of a taken create | 2,455 | 2,493 | 0 |
| T1 requests after an entry | 4 | 0 | 0 |
| freezes / changes moved | 3 / 15,632 | 2 / 10,106 | 2 / 10,100 |
| checkpoint replay, ms | 25.2 | 6.3 | 6.2 |

In 12 of 14 captures on the head, all 10,000 unlinks cancelled, the final sync took 11.9-13.2 ms
and the wall time was 110.6-117.6 ms. In one of them an entry had taken all 10,000 creates. Two
captures stayed slow, for causes this change does not reach:

- Sample 10 (sync 112 ms): entries of 20,007 records and 1,103 blocks, 4 T1 requests, 3 freezes, 0
  cancellations. The entries wrote fewer blocks than the new trigger. The code reading gives one way
  to reach it, not yet confirmed by a counter: `place` moves an entry that does not fit before the
  region's end to its start, and `head - tail` counts the skipped blocks as used. T1 measuring written
  blocks, or an entry that does not skip, is the next item.
- Sample 11 (sync 99 ms): 16 entries and 18 fsyncs, 2 entries that did not fit (`sf.rq.full`), 2
  fsyncs that fell back to a generation sync for `records`, 2,850 cancellations.

## DEV-332(3): walk-teardown on an aged volume, and an rmdir the front end takes

### Why the headline read 1.821 and #3678's sitting 1.422

Both measured the same teardown code (#3678's head is the code on main). The difference is the
state of the Breenix volume when the row runs, not the round size, the row's position or the
sample count:

- **Round size and position.** Headline i ran round size 12, #3678 round size 4. Within headline
  i's rounds the Breenix teardown does not depend on the sample's position: the per-position
  medians over its 21 pairs are 57.8-59.5 ms for positions 1 to 12. In both sittings walk runs
  after fsync and small-files in the rig's case order.
- **What changes across the sitting.** #3678's halves ran only walk, small-files and fsync; each
  of those samples removes the files and directories it made, and its Breenix teardown is flat at
  46.6-48.9 ms per pair (median 47.4). Headline i also ran the compile rows. The compile rows build into
  `{data}/{sample}-artifacts` (userland/bbench/rig.py, `yes-dev-box` and `yes-release`), which
  no row removes, so each pair leaves about 75 directories
  and their files on Breenix's root (a census after one pair's worth of compile rows: 1,681 files,
  1,217 directories, 650 MB with the sequential file). Over the 21 pairs Breenix's `Cached` grows
  from 356 to 1,030 MiB (about 78 MiB a pair), `MemFree` falls from 1,376 to 669 MiB and the kernel
  heap peak from 191 to 373 MiB. The teardown climbs with it: pair medians 49.2, 53.4, 55.6, 58.0
  for pairs 1-4, 56-61 for pairs 5-16 and 64-70 after (106 at pair 20). Linux stays at 29.3-35.1.
- **Reproduced.** The profile attribution below ages one Breenix guest the same way (each round runs
  the compile rows, fsync and small-files before two profiled teardowns): the teardown goes from
  62.4 ms (median, rounds 1-2) to 67.1 ms (rounds 10-11), with each of its three parts (unlinks,
  rmdirs, their settle) a little slower. The simulator with the compile rows' directories added each round
  gives 70.5 ms against 62.6 without them.

The fix is judged under the headline's conditions: the paired runs include the compile rows with the disk
rows, in the rig's case order, at round size 12. Its 6 pairs cover headline i's pairs 1-6, where
main's teardown was 49-58 ms.

### Attribution on main 326974eca (9 December, 18:48-19:14 ET)

One boot of main's profile kernel in one hold of the sitting lock. Each of 11 rounds runs, in the
rig's case order, 15 samples of bobj, bld, bmake, yes-dev-box, yes-release, fsync and small-files
(their target directories stay, as in a sitting), then two walk samples whose teardown window (the
10,000 unlinks, 106 rmdirs and the sync) is captured by the profiler. Medians of the 22 captures
(rounds 1-2 and 10-11 in brackets):

| walk teardown part | main, ms |
| --- | ---: |
| wall (the row's window) | 66.4 [62.4, 67.1] |
| unlinkat syscalls (10,000 files and 106 directories) | 61.2 |
| file unlinks (front end, `unl.walk`) | 23.4 |
| of which the front-end step under the mount lock, journal record and grant included (`re.front`) | 20.0 |
| rmdirs (`rmd.remove`) | 25.8 |
| of which the settle of deferred unlinks (`fm.total`, 100 settles) | 23.0 |
| of which replayed unlink edits (`dr.unl.op`: plan 4.7, apply 3.3) | 14.2 |
| of which the rmdirs' tree-path reservations (`re.reserve`) | 1.2 |
| the final sync | 2.0 |
| of which checkpoint work (`ck.*`: data flush 0.6, node wait 0.3, reap 0.2) | 1.6 |
| getdents and openat of the walk | 1.2 |

Linux's own teardown in headline i has a median of 32.7 ms. The free-space bookkeeping is small:
the front-end unlinks' grants are inside their front step, the rmdirs' reservations take 1.2 ms and
the checkpoint's space work is inside its 1.6 ms. The largest Breenix-only cost is the rmdirs' settle: each rmdir is a tree
operation, so it applies the front end's deferred unlinks of its directory (about 100) under the
mount lock before it removes the directory, 100 times per teardown. The sampled functions are
memcpy (10 ms over the window), `btree::search` 4.5, memcmp 2.6, `Files::search` 1.8, `leaf_group`
1.5 and the allocator.

The profile kernel takes an EL1 level-2 translation fault on the direct-map page of physical
0x6c817000 (ESR 0x96000046). With `sequential` in the aging rounds it came in that row's first
sample, so the attribution leaves `sequential` out. Without it, main's run and the head's run
(below) each took the fault once, in round 10's compile rows after capture 18, in different
callers (`SlabCache::take_locked` on main, `KernelVmap::map_fresh` on the head); the rig rebooted
the guest on the same disk, and captures 19-22 (rounds 10-11) come from that second boot. Headline
i's production kernel ran 252 `sequential` samples and the same compile rows with no fault. Filed
as #3685.

### The change: an empty directory's rmdir through the front end

`BreenFs::remove_entry` on main sends each rmdir down the tree path, whose admission settles the open
generation's deferred list first. An rmdir of a directory the front end can describe now takes a
front step (`BreenFs::front_rmdir`, `OpenFiles::front_rmdir`): the directory is a directory with
size 0 and nlink 2 in the overlay's view, not held (the path cache's hold on the name is dropped
first, as the tree path does), and the caller passes the same permission check. The overlay records
the name's removal, the directory's nlink 0 and the parent's size, nlink and times; the journal
records the same `Remove { directory: true }` the tree path records, and the checkpoint applies it
in the deferred list's order, after the unlinks that emptied it, through the same removal batches.
Anything else (a non-empty or held directory, a directory with subdirectories) declines to the
tree path as before, and a full list waits for the next freeze, as an unlink does. Durability is
unchanged: the record and its replay are the tree path's.

With no rmdir settling the list, the whole teardown's 10,106 removals would wait in the final sync,
so `FRONT_REMOVE_REQUEST` (1,024 deferred removals) asks for a checkpoint and the worker applies
each run while the unlinks go on. A later operation cannot cancel a removal (`front_cancel` empties
only a create and its inode edits), so freezing a run of them loses no cancellation (the reason `FRONT_REQUEST` is half of `FRONT_MAX`).

**Check first.** `rmdir_after_front_end_unlinks_defers_the_removal` (300 front-end unlinks of
checkpointed files, then the directory's rmdir) requires the list to hold 301 changes after the
rmdir and the tree to still hold the files, the root's link count to drop, an fsync-then-crash image
to recover without the directory, and the checkpoint to leave no item of the directory or its files
and no orphan. On main it fails at "the rmdir applied the deferred unlinks"; on the head it passes.
`rmdir_settles_front_end_unlinks_in_leaf_batches` became `a_settle_applies_front_end_unlinks_in_leaf_batches`:
its subject, the leaf-batched settle, now runs from a mkdir (a tree edit), since the rmdir no longer
settles. Five frozen-generation tests used an empty directory's rmdir as their tree edit (bbench's
rmdir of its sample directory, which settled the list); they now use a mkdir, a mkdir of an
existing name (a refused tree edit) or, where the edit's grant must not be replay-priced, a
directory's rename. The simulator's crash corpus gains `Rmdir` and six teardown workloads (crash before, across
and after the checkpoint, a name re-made after the rmdir, a directory emptied of a subdirectory).

**Simulator.** Interleaved runs of main, the head and the head without `FRONT_REMOVE_REQUEST` (3
repetitions each, fsync, small-files and walk, 6 samples a case): walk teardown medians 46.5, 46.4
and 64.7 ms. The simulator's native timing drifts between runs (main's three repetitions: 57.8,
42.7, 46.5 ms), so only interleaved runs compare. Full crash set on the head: 11,226 checks, 0
failures (14 front-end rmdirs).

### Attribution on the head 71b6e63cc (9 December, 19:31-20:09 ET)

The same boot shape as main's (11 aging rounds, 22 captures), the head's profile kernel:

| walk teardown part | main, ms | head, ms |
| --- | ---: | ---: |
| wall | 66.4 | 66.5 |
| unlinkat syscalls | 61.2 | 51.2 |
| file unlinks (`unl.walk`) | 23.4 | 33.5 |
| of which the front-end step (`re.front`) | 20.0 | 28.3 |
| rmdirs (`rmd.remove`) | 25.8 | 0.4 |
| of which the settle (`fm.total`) | 23.0 | 0.0 |
| the final sync | 2.0 | 12.3 |
| checkpoints in the window (`ck.freeze`) | 1 | 5 |
| worker replay of the deferred list (`ck.replay`) | 0.0 | 27.8 |
| checkpoint data flushes (`ck.data_flush`) | 0.6 | 13.5 |
| kernel CPU sampled in the window | 65.4 | 97.6 |

The settle left the foreground, but the teardown did not get shorter. The worker's replay of the
same 10,106 removals took 27.8 ms against the foreground settle's 23.0, each of the 5 checkpoints
paid a device flush, the front-end unlinks took 1 us more each while the worker ran beside them,
and the final sync waited for the checkpoint in flight and then its own (12.3 ms). Kernel CPU in the
window grew by 32 ms. On this rig a teardown gains from the front-end rmdir only if the worker's
replay and per-checkpoint costs come down, or the foreground's unlinks stop slowing while it runs:
the next items, not this lane's.

### Result: paired runs against main (9 December, 20:38-21:34 ET)

Before is main 326974eca, after is the head 5a007e52f (its kernel on main's image and probes), 6
pairs a half at round size 12, the compile rows, fsync, small-files and walk in the rig's case
order, each half with its own Linux guest. The rig's paired medians with 95% bootstrap intervals:

| row | before | after | verdict |
| --- | --- | --- | --- |
| disk.walk-teardown | 1.871 [1.451, 2.495] | 1.668 [1.558, 1.906] | no change |
| disk.walk | 0.912 [0.662, 1.172] | 0.852 [0.735, 0.894] | no change |
| disk.small-files-sync | 1.343 [1.106, 1.654] | 1.213 [1.016, 1.302] | no change |
| disk.fsync | 0.340 [0.201, 0.363] | 0.248 [0.194, 0.338] | no change |
| disk.create | 1.484 [1.203, 1.784] | 1.280 [1.156, 1.408] | no change |
| disk.unlink | 0.897 [0.686, 1.089] | 0.777 [0.691, 0.843] | no change |

Breenix walk teardown, 72 samples a half: before 48.1 / 53.7 / 56.9 / 79.3 / 88.7 ms (min, q1,
median, q3, max), after 44.2 / 49.8 / 54.8 / 59.0 / 70.8; Linux 33.5 and 31.6 ms medians. The
before half's Breenix guest ran 24 of its 72 teardowns at 76-89 ms, the 24 samples of pairs 4 and
6, where its create and small-files-sync ratios are highest as well; that widens the before
intervals. The after half's slowest teardown is 70.8 ms. Neither half's intervals separate, so the change is recorded as no change, as the head's
attribution predicts. The ARM64 service-sequence gate passed once at the head (structure preflight
110/110).

## Findings carried from closed issues

- **#3590** (closed, superseded by v2): a namespace operation's B-tree plan rebuilt its spare
  nodes on each operation, because `EditPool::clear` trimmed the pool below what a create (4
  item changes) or an unlink (5) plans. A plan also grew its spares to the cap rather than to
  its need: a create planning 28 internal spares grew 42. At 3594568e8, growing spares cost
  about 1.2 us of create's 2.7 us plan and 2.0-3.0 us of unlink's 3.7-4.9 us plan. v2's
  in-memory namespace removes the foreground edit pools. A host-test note from the same
  issue matters here too: a thread-local with a destructor registers it with std on first
  access, which allocates. The simulator's worker-scope seam is a plain function pointer for
  that reason.
- **#3588** (closed, superseded by v2): while generation N publishes, each foreground edit in
  N+1 asked for another background publication. The trigger compared the outstanding grants of
  both N and N+1 with half of free space, and N's grants alone usually pass that line. The
  worker froze N+1 as soon as N installed, so up to 7 metadata-trigger commits cascaded in one
  bbench round, each replay holding the mount lock against the foreground (153 ms of wait and
  108 ms of replay in one sample). The fix counted only the open generation's grants. v2's
  checkpoint scheduler replaces the trigger; it must not count a frozen generation's grants
  toward the next checkpoint.
