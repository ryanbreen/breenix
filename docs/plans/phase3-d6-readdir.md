# Phase 3 D6 BreenFS directory enumeration

Lane S, December 2, 2026. DEV-198(4) makes the directory-entry run
conditional on the timed walk spending most of its time in getdents or
directory decoding. The profile at main does not meet that condition.

## Main profile

The ARM64 QEMU rig ran `d6walk-main-20261202` at `449d4a7e3` under
`breenix-bench-sitting`. The 1-minute and 5-minute loads were 3.72 and 5.94
at launch. The warm-up and the profiled sample each enumerated 10,000
files in 2.026209 ms and **2.358459 ms**, respectively. The profiler kept 2,151
samples at 4 kHz and dropped zero over the whole 505 ms case window.

The walk timer brackets the `read_dir` loop in
[`io_work.rs`](../../userland/bbench/src/io_work.rs). Setup creates the
tree before that loop and cleanup enumerates it again after the timer.
The whole capture records 428 `getdents64` calls, 3.661 ms from entry to
exit and 2.46 ms of estimated CPU time. It also records 112.311 ms of
`openat` and 366.927 ms of `unlinkat`, mostly setup and cleanup.

The timestamped samples isolate the timed loop more closely. The last
definite setup sample is in `EditStore::reserve_owned` under `openat` at
116.093 ms relative to capture start. The first cleanup `unlinkat`
sample is at 118.846 ms. With the 2.358459 ms row timer, that bounds the
timed loop's start to approximately 116.093–116.488 ms. All admissible
windows contain the following eight samples from bbench's thread.

| Sample context | Count | Sampled work |
| --- | ---: | --- |
| `getdents64` | 3 | Kernel allocation, kernel deallocation and one ordered B-tree range walk |
| `openat` | 3 | Kernel allocation, preemption and a kernel copy |
| User space | 2 | `ReadDir::next` and `memset` |

The boundary can include up to two more samples, one in `openat` and
one in `newfstatat`. The getdents count remains three. These samples
attribute running CPU at the sampled PCs. They give neither exact
per-phase syscall intervals nor allocator callers. The case-wide
getdents total includes the second traversal during cleanup.

## Prediction and decision

| Row | Before, same source tree | Gap-plan prediction | After |
| --- | ---: | ---: | --- |
| `disk.walk` | 1.730× | 1.21× from a planned 2.13× baseline | — |

The before reference is `d2lock-after-20261202`, 2.193708 ms on Breenix
and 1.267893 ms on its paired Linux run, five samples each. Its Breenix
commit `2e92aedd0` has the same Git tree as the profiled main merge.
The 1.21× target is from rank 10 of the
[phase 3 gap plan](phase3-gap-plan-20261201.md). The current profile
does not support that prediction for a decoded entry run alone.

The fixture enumerates 106 directories. Each listing, including a shard's
100 files, fits in our libc's 8 KiB directory buffer and in a single
BreenFS readdir pass. The first call per directory still needs to build
a decoded run from freshly created entries. A run could avoid later
range seeks at EOF and reuse the decoded names during cleanup. The timed
loop has no subsequent data-bearing call for those listings, and the
warm-up builds and removes a separate tree.

Stop at the DEV-198(4) gate. The other rows have no D6 prediction because
the entry-run change is on hold. The raw dump, receipt, symbolized report
and build identity are in
`~/Library/Caches/breenix-bench/profiles/d6walk-main-20261202/`. The
timestamped bbench sample listing is in
`~/Library/Caches/fastr-rollout/2026-12-02/d6readdir/walk-timeline.txt`.
