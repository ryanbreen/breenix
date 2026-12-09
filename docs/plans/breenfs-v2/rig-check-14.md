# BreenFS v2 rig check 14 (DEV-323(2))

Rig checks 10 to 13 (#3649, #3653, #3660, #3661) took disk.walk-teardown from 9.45 to about 2.7
and disk.small-files-sync from 3.6 to about 2.0. This round attributes both rows on main per
syscall and per deferred step, fixes the largest cost and the next one, answers the review
Minors of PR 3661 in the code it touches, and measures the result in one paired sitting.

## Attribution on main

One profile boot in one hold of the sitting lock (06:34 ET), on the profile kernel built from
main 29c03d40d with RIG.md's stage inputs. The phase probe runs each case three times and
captures each phase once a run. Each of the 15 captures reconciles the sampled CPU with `/proc/stat` busy
time summed over the 4 vCPUs; the 15 of 15 captures' errors are 0.0% to 4.5%, inside the 10% bound.
Figures are medians of 3. Syscall times run from entry to exit on the calling thread; worker
steps are the profile's work slots (`unl.*`, `rmd.*`, `re.*`, `fm.*`, `dr.*`, `ck.*`).

Linux's guest figures are from rig check 13's receipts (median of 24, CPU summed over 4 vCPUs):
walk teardown 30 ms CPU and 33.6 ms wall; small-files create 40-50 ms CPU, stat 0-10, unlink 30,
sync 0 (wall 3-6 ms).

### disk.walk-teardown (Breenix busy 87 ms [79, 93], window 96 ms; Linux 30 ms)

| part | ms | of it |
|---|---:|---|
| `unlinkat` of 10,000 files | 25.5 | path walk and front-end unlink 22.2 (front-end unlink 18.5), dirfd 1.7, credentials 0.9, copy-in 0.5, tail 0.3 |
| `unlinkat` of 106 directories (rmdir) | 39.5 | remove 36.6, resolve 2.9; the mount lock's foreground settlement of the deferred unlinks 33.7 |
| of which, settlement of 10,000 deferred unlinks | 33.7 | 200 batches, 50,000 edits: staging 18.5, plan 8.6, apply 5.4, spares 1.0 |
| `sync` | 24.8 | orphan reclaim 9.45 (check 4.0, edit 2.6, item reads 1.5), node wait 5.7, data flush 5.0, node writes 2.2 |
| `getdents64` and `openat` | 1.2 | |
| sum of parts | 91.0 | against 87 ms busy: 4.6% |

The sampled split agrees: kernel time in the probe's syscalls 36.4 ms, the unlink replay 31.2,
orphan reclaim about 9, front-end grant pricing 2.0. The unlink replay's sampled functions are
led by value copies (`memcpy`), two `search` functions and allocation.

### disk.small-files-sync (Breenix 184-209 ms wall; Linux 84-92 ms)

| phase | busy, ms | calling thread | worker and other vCPUs |
|---|---:|---|---|
| create | 87 | `openat` 34.5 (3.45 us), `write` 23.4 (2.34 us), `close` 3.6 | replay of 8,192 creates 13.7 |
| stat | 43 | `newfstatat` 16.3 (1.63 us) | dirty drain 10.9, create replay 7.7, checksums 2.3 |
| unlink | 76 | `unlinkat` 34.7 (3.47 us; front-end unlink 22.1) | kernel threads 23.9, checksums 7.3 |
| sync | 94 (window 95-117) | `sync` 97.3 wall | unlink replay 29.5 (staging 16.6, plan 7.3, apply 4.0), orphan reclaim 22.0 (orphans 14.4: edit 7.7, check 3.9, item reads 1.6), data 13.3 (check 8.0, flush 3.2), files 10.4, checksums 9.1, settle 7.4, node wait 4.6, install 2.9, node writes 2.8 |

Each small-files sample freezes three generations, two of them asked for by the front end
(`front_request`): the create burst reaches FRONT_REQUEST = 8,192 deferred changes at file
8,192, and that generation's checkpoint writes the 8,192 files (data included) during the stat
and unlink phases. The unlinks that follow can no longer cancel those creates, which
`front_cancel` does only within the open generation, so the sync replays 8,193 removals and
reclaims their orphans.

### Largest cost

Replaying deferred unlinks: 33.7 ms of walk teardown's rmdirs and 29.5 ms of small-files' sync,
plus orphan reclaim behind them (9.45 and 22.0 ms). In small-files the whole chain (replay,
reclaim, data writes, and the stat and unlink phases' checkpoint work) exists because the
generation froze part-way through a 10,000-file burst.

## Fixes

1. **Front-end bound 16,384 to 32,768** (`FRONT_MAX`; the request stays at half, now 16,384).
   A 10,000-file create, stat and unlink cycle stays in one open generation and each unlink
   cancels its create. Simulator, alternating A/B, 3 rounds, 10,000 files: small-files sync
   101.2 to 18.6 ms, unlink 4.35 to 3.68 us, create 9.23 to 9.28 us (no change), walk teardown
   161 to 157 ms (no change). At 40,000 files, beyond one generation either way: sync 46.9 to
   90.4 ms and unlink 8.1 to 9.4 us, create 9.95 to 9.86 us; the final sync carries the larger
   last generation. This is a trade made for the 10,000-file working set; iteration 86 found
   65,536 slowed namei and write on the rig, so the sitting's create and walk rows check 32,768.
   Deviation from design 7 4.2 (bound 16,384), recorded in design.md.
2. **One read each of an unlink's bucket, victim inode and parent inode** in
   `Files::unlink_edits` (it read the bucket and the victim's inode twice). Test: the rmdir
   settlement of 300 deferred unlinks finds 916 stored items by point lookup, 1,521 on the old
   code. Simulator, 4 rounds against fix 1 alone: walk teardown 128.6 to 124.3 ms.

The simulator's crash set (`breenfs-sim crash --set full`) after fix 1: 11,113 checks, 0
failures.

## #3661 review Minors in the code touched

- Minor 3: both shortage checks now compute D10-1R's allowance from its definition
  (`d10_allowance`), not from `available_single_root`; the shortage-wait test requires at least
  one refusal where the unit bound, not main's formula, sets it (1 of 3 in the fixture).
- Minor 4: `deferred_creates_of_long_names_settle_in_halved_batches_and_log_in_order` runs 64
  front-end creates of 255-byte names through `Files::batches` while N is frozen.
- Nit 1: `Files::batches` says why an apply error may drop its count.
- Minor 1 (btree.rs), Minor 2 (txn.rs) and Nit 2 (btree.rs) are in files this round does not
  touch.

## Predictions (written before the sitting)

Paired medians, Breenix over Linux, against origin/main in a detached worktree:

- disk.small-files-sync moves down, from about 2.0 to 1.3-1.6. Its sync phase's guest CPU falls
  from about 88 ms to 15-35 ms; create and stat CPU fall by the checkpoint work that no longer
  runs during them (about 10-20 ms together).
- disk.unlink: down or no change (simulator 15% lower per call).
- disk.walk-teardown: no change, with teardown CPU 2-6 ms lower (fix 2 removes about two point
  lookups of the 7 an unlink's replay made).
- disk.create, disk.stat and disk.walk: no change. A create or walk move up would mean the larger
  overlay costs namei, as iteration 86 found at 65,536.
- No row moves up.

## Sitting

Pending.
