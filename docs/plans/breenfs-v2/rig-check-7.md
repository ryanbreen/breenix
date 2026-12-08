# BreenFS v2 rig check 7 (DEV-309(4))

Rig check 6 (`rig-check-6.md`) removed create's tail: after fix 4, no create in 40 was above
15 us. Its after half still had a middle group of creates at 6.8-15 us per file (10 of 40, and
5 of 40 in the before half), with no checkpoint write during the sample. That group now sets
create's median. This check attributes the group, fixes its largest cause, and measures the fix
with 5 pairs.

## What rig check 6's receipts already show

The production receipts of rig check 6's sitting d (`heap7.py`, `stat7.py` over its after half)
split the samples by the kernel heap:

- **Fast samples** (median 5.10 us per create, 20 of 40) start with the heap 40-90 MB below its
  later level, and the heap grows 25-90 MB during the sample.
- **Middle samples** (median 6.82 us, range 5.17-8.38) start at the heap's high level, about
  1,780-1,800 MB free against 1,832-1,873 MB, and the heap grows less than 3 MB during the
  sample. Samples 28-32 hold the heap flat for five samples in a row, and 5 of those 5 are in the
  middle group (6.98-8.38 us).
- stat (0.61-0.81 us) and unlink (2.0-2.4 us outside checkpoint samples) do not change between
  the groups. Per sample, the medians are 277 and 308 context switches, 60 and 74 reschedule
  SGIs, and 50,512 and 50,520 syscalls.

A flat heap over a sample is what code reading predicts when no checkpoint freezes during the
sample's creates. The front end's unlinks then cancel the creates their births still hold
(design 7.2), and those files' pages and inodes go with them. In the fast samples a freeze
ends the births, so the unlinks leave orphans whose memory stays until a checkpoint. No freeze
during the creates means a generation was still publishing while they ran, or the worker was not
asked for one. The receipts cannot say which, or where the create's time went. Rig check 6's
profile-feature sitting (c) did not reach the flat state: its heap grew 14-53 MB in each of its 19
samples without a device write, and its creates outside the tail were 6.5-9.3 us.

## Attribution sitting: instrument

Deviation from the brief, in one sentence: since rig check 6's profile-feature kernel added
about 45% to a create and did not form the flat-heap state, the sitting runs two scratch kernels
in one hold of the lock, the production kernel with cheap counters (run A) and the
profile-feature kernel with the same counters (run B). Both are scratch builds in detached
worktrees and are not pushed. Each run uses rig check 6's paired flow (5 pairs, round size 8,
`fsync,small-files`), and records no series.

The counters (`attr7_*` lines of `/proc/breenix/fs-mutation-costs`) are:

- each openat, write, close, newfstatat, unlinkat and mkdirat syscall's count and time;
- the front-end create's stages, each timed: the mount-lock wait, the checks, the grant, the
  overlay and deferred-list update, and the open-file finish;
- at each front-end create, whether a frozen generation is pending, has a frozen front list or
  is replaying, and the sizes of the overlay, the deferred list, the priced node set, the replay
  log and the journal buffer;
- the front end's own counters (creates, cancellations, waits for a full list, declines by
  cause);
- on run B, the per-CPU tallies of allocations, lock acquisitions, IRQ masks and preemption.

bbench reads that file, `/proc/stat`, `/proc/meminfo` and `/proc/interrupts` at the create
phase's start and end, so each delta covers the timed creates only (`ana7.py`).

## Attribution sitting: prediction (written before it)

- Run A forms the middle group: at least 5 of 40 samples at 6.8-15 us per create.
- In the middle group a frozen generation is pending for at least 80% of the front-end creates;
  in the fast samples, for at most 50%.
- In the middle group the deferred list is longer, and fewer than 10% of the front creates
  wait for a full list (`full`).
- Most of the middle group's excess per create (at least 60%) is inside the filesystem's
  create stages (checks, grant, overlay and deferred-list update, finish). The mount-lock wait
  takes less than 20%, and context switches and interrupts per file do not change by more than
  20%.
- Run B does not form the flat-heap state, as in rig check 6's sitting c.
