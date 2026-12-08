# BreenFS v2 rig check 6 (DEV-308(3))

Rig check 5 (`rig-check-5.md`, on #3594's branch) moved create down with fix 1 and fix 2, but 7
of its 40 after samples stayed above 15 us: 20-28 us while a checkpoint wrote 527-678 blocks
during the creates (samples 22, 23 and 28), and 16-18 us with about 95 writes and 2 flushes
(samples 7, 16, 29 and 38). The simulator no longer shows a tail at that head. This check
attributes the rig's tail with the profile kernel, fixes its largest cause, and measures the fix
with 5 pairs.

## Instrument

59111efc3 (profile kernels and the simulator only): each wait inside a create's or write's
`wait` span is also timed as its own phase, by what it waits for: a full front-end list
(`wait-front-full`, `front_await_freeze`), space (`wait-space`: a refusal while a generation is
pending, or reservation pressure's publication), a busy release view (`wait-release-busy`) and
the dirty limit's throttle (`wait-dirty`). A `freezes` line counts each checkpoint freeze under
each condition true at it (`deadline`, `background`, `requested`, `front_request`, `grants_due`,
`reservation_pressure`, `pressure`, `orphans`) with the front-end changes (`moved`) and dirty
bytes it took. The existing per-sample spans give the mount-lock wait
(`foreground-lock-wait`), the write path's admission and pages, and the checkpoint's phases;
the PC samples give what each thread ran in the stretches where bbench took no sample.

The wait sites and the freeze counts are statics (1618bd602, below), summed over the process's
mounts. Under `cfg(test)` that made a host test's mount report change between two reads while
other tests' mounts froze (`metadata_verification_cause_and_node_are_recorded` failed once at
b478010a4), so they are built only into profile kernels now, not the host tests or the
simulator.

## Profile sitting: prediction (written before it)

One hold of `breenix-bench-sitting`; the profile kernel at 59111efc3 (main 9ddcc6680 plus the
instrument); `small-files`, 40 samples, each profiled.

- The tail reproduces under the profile kernel: at least 3 of 40 samples above 15 us per create
  (rig check 5: 7 of 40; the profile kernel adds about 10% to a fast sample).
- Code reading names one mechanism for both shapes. A checkpoint N is in flight when a sample's
  creates start; the creates fill the open list to FRONT_REQUEST, which cannot freeze while N
  publishes, and then to FRONT_MAX (16,384 changes, about 8,200 files, about 50 ms of creates),
  where each further create waits in `front_await_freeze` for N's install and the next freeze.
  The tail is then N's remaining publication time, 100-200 ms per tail sample.
- So, in each tail sample, at least 70% of the create's extra time over the sitting's fast
  median is `wait-front-full`; `wait-space`, `wait-dirty`, `wait-release-busy` and
  `foreground-lock-wait` together are below 20%; the bbench thread's PC-sample gaps fall in the
  same stretch, while the commit worker runs (drain-dirty, prepare-reap, write-cached).
- The checkpoint in flight at a tail sample's creates was frozen by a request (`requested`)
  carrying more than 8,192 moved changes, or by the 5 s interval (`deadline`), not by
  `background` dirty share or `grants_due`.

If the tail's time is not mostly `wait-front-full`, the prediction is wrong and the attribution
follows the spans that hold it.

## Profile sittings: results

- **Sitting a (14:20 ET, 59111efc3).** The guest stopped after the boot's BreenFS CRC-32C line
  and the rig gave up at its 240 s SSH timeout; no sample. The instrument's new `Costs` fields
  had grown `mount_recovered`'s frame from 40,656 to 43,360 bytes on the ARM64 boot stack
  (64 KiB), and the root mount no longer fit. 1618bd602 moves the wait sites and the freeze
  counts to statics, and the frame is 40,656 bytes again. The profile kernel's mount sits about
  2.7 KB from that limit; a Minor hazard for the next field added to `Costs`, not fixed here.
- **Sitting b (14:46 ET, 1618bd602, profile kernel with PC sampling).** 0 of 40 samples above
  15 us: creates 5.98-6.82 us. Each freeze was `requested` with `front_request`, moving about
  8,200 changes (24,584 across two freezes in one sample). The tail did not form under the
  sampling kernel.
- **Sitting c (14:56 ET, attribution).** Deviation from the brief, in one sentence: since the
  sampling kernel did not form the tail, a third hold of the lock ran rig check 5's paired flow
  (5 pairs, round size 8, `fsync,small-files`) on a scratch build of 1618bd602 whose kernel
  has the `profile` feature without sampling and whose bbench receipts carry
  `/proc/breenix/fs-mutation-costs` (never pushed; series not recorded, since it is not a
  measurement of either half). 8 of 40 small-files samples had creates at 20.1-31.2 us
  (samples 4, 5, 6, 11, 14, 21, 28 and 38), against a median of 7.91 us for the other 32.

Where each tail sample's create time over the others' median went (`tail6r.py`, per sample):

| Span | Others' median (us per create) | Share of each tail sample's excess |
|---|---|---|
| `create.wait-space` | 0.00 | 53-106% (11.7-16.5 us per create) |
| `create.wait-front-full` | 0.00 | 0-23% |
| `create.wait-release-busy`, `create.wait-dirty` | 0.00 | 0% |
| `foreground-lock-wait` | 0.18 | -1 to 3% |
| `write.write-admit`, `write.write-pages` | 0.28, 0.89 | -1 to 2% |

The tail's time is a space refusal, not a full list. The refused creates' receipts show the
volume's free space at 1,914,323 blocks with a 10,485-block reserve, while the frozen
generation held 1,901,143 blocks of grants (or the open one 1,894,472-1,907,911), against create
requests of 1,052-1,356 blocks; each create waited for N's preparation to release N's excess
(`settle_prepared`) or for N's install. The freezes in flight at the tail samples carried
`grants_due` (all 8) and `reservation_pressure` (6 of 8); samples 4 and 5 froze exactly 16,384
changes.

The prediction was wrong on its main point (`wait-front-full` at least 70%), and right that the
in-flight checkpoint had been frozen by a request with more than 8,192 moved changes.

### Mechanism (code, then the simulator)

The grants come from bbench's `rmdir` of its sample directory, a tree-path edit. While N is
frozen, it settles the front end first: N's list onto N+1's scratch fork (fix 2 counts that as
N's), then the open generation's own list. On a scratch fork, `Files::orphan_fs_nodes` prices
each orphan at the per-orphan estimate, twelve FS nodes per level (72 blocks at level one),
uncapped, because N's preparation can still add nodes to the trees the cleanup will run on
(#3586 review). The open list's unlinks each become such an orphan, and `reserve_namespace`
charges the rmdir the whole rise: a backtrace on each grant above 20,000 blocks in a simulator
sitting on the rig's image showed the rmdir's grants at 903,768-1,018,676 blocks, and the
largest per-sample charge at 1,252,840. The front end's retained grants had already priced that
work on the nodes it can copy (design 7, "Space"). On the rig, whose worker lags further, lists
reach 16,384 changes and the generations' grants reach the volume's free space.

The simulator has the cause but not its consequence: its frozen generations hold fewer grants
(at most 1.25 M blocks against 1.95 M free), so no create is refused. It is not recalibrated in
this round; the host test below pins the mechanism.

## Fix 4

e4e78272b. `MountState::front_materialize` measures the fork's settled debt before and after
applying the open list on a scratch fork, and counts the rise as reserved and as the fork's
share (`front_frozen_reserved`, renamed `fork_reserved`, which now holds both lists' rise).
`front_landed` prices the landed debt as an admission does, with the orphans' cleanup under N's
installed trees' topology bound (DEV-286(c)), and falls back to the settled estimate when that
walk's read is refused; it charges the shortfall up to the share, as fix 2 does.

- Host test `a_tree_edit_is_not_charged_the_fork_price_of_the_open_lists_unlinks`: 1,025
  open-list unlinks while N is paused, then an rmdir. Without the credit the rmdir is refused
  space and waits for N's publication (the 20 s watchdog fails it); without the walk at
  landing, N+1 holds 3,976 blocks of grants for a settled debt of 147,728. It passes on the fix.
- Simulator, one round of 8 on the rig's image: the largest per-sample charge falls from
  1,252,840 to 253,672 blocks; the open generation's grants at each freeze stay at or below
  170,000 blocks, against a request trigger of about 965,000.

## Paired sitting: prediction (written before it)

One hold of `breenix-bench-sitting`, rig check 5's method: before is origin/main ac99988ff
(fixes 1-3) in a detached worktree, after is this branch's head (the commit adding these
predictions, whose code is b478010a4's: fix 4 merged with ac99988ff), each half one paired
run with its own Linux guest, `--paired --count 5 --round-size 8 --cases fsync,small-files`,
built with RIG.md's inputs. Each half reports the
rig's paired median and its 95% two-level bootstrap interval; a row moved only if the intervals
do not overlap. Each series is recorded with `vigil-cli breenix bench record`.

- **disk.create.** Before half: like rig check 5's after half and sitting c, 5-9 of 40 samples
  above 15 us, paired median 1.35-1.50. After half: no sample above 15 us (no create is refused
  space while N prepares), at least 27 of 40 at or below 6.8 us, paired median 1.30-1.45. A
  round's ratio is the median of its 8 samples, which 1-3 tail samples barely move, so the
  predicted verdict is **no change**; moved down only if the before half's tail lands in enough
  rounds to lift their medians.
- **disk.unlink.** Fix 4 changes no work in the unlink. No change.
- **disk.stat.** Unchanged path. No change.
- **disk.fsync.** The fsync case makes no tree edit while a list is frozen. No change.

No row is predicted to move up.
