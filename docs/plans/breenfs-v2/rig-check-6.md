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
