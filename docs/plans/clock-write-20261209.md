# Sequential-write investigation for #3642

## Starting evidence

Sequential-write rose in two sittings, from 1.098 to 1.162 and from 0.981
[0.952, 1.036] to 1.067 [1.041, 1.078]. The second sitting's profile showed
21 device flushes on each build. Their total time rose from 70.8 ms to
187.9 ms, while block data writes stayed near 40 ms. The profile identified
the cost of the flushes. Its saved filesystem snapshots add the wait reasons.

| Writer wait in the historical capture | Main `a708d4138` | Head `7a04d9608` |
| --- | ---: | ---: |
| Dirty limit | 3 waits, 97.65 ms | 7 waits, 196.53 ms |
| Space reservation, full front list and busy release view | 0 waits | 0 waits |
| Total write wait | 98.04 ms | 198.10 ms |

The captures had seven checkpoint freezes each. In the filesystem's
publication-only counters, 14 flushes took 70.16 ms on main and 185.78 ms
on the head. The main capture counted 11 clock reads totalling 5.62 µs.
Both captures counted 0 realtime sets and slews. The extra dirty wait
coincided with slower flushes of the same number of checkpoints.

`BreenFs::admit` parks a writer on the dirty pool's progress channel
after a charge fails. The frozen generation's pages still count against
the limit during its device flushes. Installing the durable generation,
or finishing its replay when one is pending, releases that charge and
wakes throttled writers. A longer barrier can therefore extend the
foreground write phase even when data transfers take the same time.

## Predictions

- The page is initialized after counter calibration and mapped at process
  creation. The only subsequent stores are in `publish_wall`, reached by
  explicit realtime steps and slews. The counter reader, timer tick and
  write loop do not invoke that function. If the shared page drives the
  slowdown, the timing should reproduce with the page mapped even when the
  executable receives no `AT_BREENIX_CLOCK` entry and uses the syscall.
- The sequential workload samples `Instant::now()` before opening the file
  and after the loop of 1 MiB writes. The fast clock shortens the startup
  delay between the first time read and file creation. If
  this changes when the writer reaches the dirty limit relative to the
  commit worker, the fast and syscall controls should differ in completed
  dirty-limit waits or their elapsed time. If the number of dirty waits
  stays comparable and barrier time changes with their duration, that
  points to variability in commit completion instead of earlier admission
  pressure.
- The descriptor lookup runs on file mmap. The munmap guard runs when
  walking mapped leaves for an unmap. Neither should change writes within
  the stream. The lookup is measured on its own and the munmap guard is
  measured with the clock page present, comparing rejection of an
  intersecting range with skipping the clock page.

## Measurement

Use the paired ARM64 rig with a profile kernel on each Breenix build and
its own Linux guest. Run three pairs of eight sequential samples and
snapshot `/proc/breenix/fs-mutation-costs` around each Breenix round.
The profile feature supplies dirty-limit, space, front-list and
release-view wait counters. The snapshots are taken outside the timed
probe and include mount activity throughout the round. Report
counts and elapsed time per successful sample, and keep the paired
Breenix/Linux medians and the rig's 95% bootstrap intervals.

The kernel-only splits share digest-verified copies of the staged root
and probes when their guest build inputs match. Each split has its own
kernel and its own Linux guest run.

The rig's sequential case verifies the file by reading it after fsync.
The comparison uses the write timer, while the round counters also
cover readback and probe cleanup. Page-cache snapshots record the
dirty thresholds and the number of admissions that throttled.

After the paired rounds, capture one more sequential sample under bprof
on main, the mapped-page syscall control and the full head. Use the
syscall tallies to check whether anything changed the wall clock during
the sample and the block tallies to distinguish flushes from data writes.

The loader's existing host tests exposed a separate issue during this
work. Exec now emits the clock entry only when the page is available,
and computes the stack footprint from the same choice.

## Profile results

Each build completed three paired rounds of eight samples per guest.
The values are paired Breenix/Linux medians with 95% bootstrap intervals.
An overlapping interval is reported as no change.

| Build | Commit | Sequential-write [95% CI] | Versus main |
| --- | --- | ---: | --- |
| Detached main | `bba3b7faf` | 0.991 [0.778, 1.048] | baseline |
| Descriptor lookup only | `f7b3ace57` | 1.062 [0.990, 1.355] | no change |
| Clock plus page, with intersecting munmap refused | `3e5657927` | 1.032 [1.023, 1.244] | no change |
| Clock plus page, with the munmap skip | `11ddfd8be` | 1.018 [0.975, 1.174] | no change |
| Mapped page and munmap skip, with syscall clock reads | `f1ac08300` | 1.043 [0.949, 1.160] | no change |
| Full branch | `5ae5c7370` | 1.057 [1.041, 1.093] | no change |

| Build | Throttled admissions | Write dirty-limit waits | Write dirty-limit time | Publication flushes | Publication flush time |
| --- | ---: | ---: | ---: | ---: | ---: |
| Main | 6.08 | 6.33 | 150.88 ms | 15.42 | 105.23 ms |
| Lookup only | 6.08 | 6.46 | 142.06 ms | 15.50 | 101.99 ms |
| Clock with refusal | 5.83 | 6.08 | 134.00 ms | 15.50 | 89.08 ms |
| Clock with skip | 5.62 | 5.75 | 117.03 ms | 15.25 | 72.25 ms |
| Mapped page with syscall reads | 5.50 | 5.75 | 115.99 ms | 15.33 | 84.51 ms |
| Full branch | 5.96 | 6.25 | 115.90 ms | 15.33 | 73.81 ms |

The counter table gives means per Breenix sample. An admission is counted
once when it first throttles. That admission can issue another wait after
it wakes if its charge still cannot fit. Space reservation, a full front list
and a busy release view each recorded 0 write waits across the 144 samples.
Total write wait averaged 151.87 ms on main and 116.86 ms on the head.
The time outside the named waits was 0.99 and 0.96 ms respectively and
includes taking the mount lock and materializing its view.

The clock-and-skip build and its syscall control both averaged 5.75
dirty-limit waits per sample, with 117.03 ms and 115.99 ms respectively.
Their paired intervals overlap. The syscall control keeps the frame
mapped and suppresses its auxv advertisement. Its warmed capture
counted 22 clock syscalls taking 8.25 µs in total, compared with 24
and 10.58 µs on main. The full head counted 0 clock syscalls. The
three captures counted 0 realtime sets and slews. The full-head
and main warmed captures each saw 24 block flushes, taking 68.30 and
68.67 ms respectively. Block data writes took 38.37 and 39.57 ms.

## Conclusion

The historical delay was spent waiting for dirty pages to clear the
commit barriers. Main reproduced substantial dirty-limit waiting with
no clock page. The mapped-page syscall control and the fast-clock build
had the same wait count, and the full branch spent less time throttled
than main in this sitting. The measurements did not reproduce an
increase in sequential-write or support a link to either clock mechanism.
The source of the earlier device flush latency remains unresolved.

The companion readback row moved up, from 0.993 [0.765, 0.994] to 1.027
[1.010, 1.040], on these profile kernels. The investigation covered the
preceding write phase.

Vigil holds the Linux and Breenix series for each
`clock-write-{main,lookup,clock,clock-skip,page-syscall,head}-<commit>-20261209`
run. The full branch is eligible to leave draft under DEV-316(4).
