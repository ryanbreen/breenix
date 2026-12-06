# Futex attribution for `compile.yes-dev-box`

DEV-297(8) reports 36,873 futex calls per sample on Breenix after #3595,
down from 40,995, with 1,712 on the Linux reference. The measurement asks
which userspace paths make the remaining calls and how many actually need a
kernel wait or wake.

## Prediction before the sitting

The source has two candidates beyond condition-variable signals. In
`libs/libbreenix-libc/src/pthread.rs`, `plain_take` can carry the `WAITERS`
bit through a successful acquisition after contention. The matching unlock
can then enter `FUTEX_WAKE` after the last waiter has already left. The
allocator guard in `libs/libbreenix-libc/src/stdlib/alloc_cache.rs` has its own
waiter bit and private futex. If either path explains much of the gap, the
profile should show a large group of zero-waiter wakes paired with that
path's waits. A high share of waits that entered the queue would instead
point to contention before the syscall. The profile measures each path's
share before making a fix recommendation.

The hosted compiler and Cargo both use Rust fork `a763a7dd7`. In that
checkout, `library/std/src/sys/sync/{mutex,condvar,thread_parking}/mod.rs`
select the pthread backends for Breenix. The mutex and condvar reach libc
through `library/std/src/sys/pal/unix/sync/{mutex,condvar}.rs`. The pthread
parker in `library/std/src/sys/sync/thread_parking/pthread.rs` uses the same
PAL mutex and condition variable. This establishes the routes available to
std. The caller counts establish their contribution.

## Measurement

The ARM64 `profile` kernel uses the existing `bprof` capture window and
executable mapping records. It records the saved EL0 SVC address and link
register, then resolves them against the ELF files staged in the image. The
generic libc syscall and cancellation entry wrappers use the link register
when it resolves to a caller. Inlined syscalls use the SVC site. The reports
keep unresolved sites visible. The local hosted libc supplies symbols for
`/lib/libc.so`; the pinned K5 libc supplies its ABI reference.

An entry counts regardless of its return value. The report groups the
operation after masking the private and clock flags. `WAIT` and `WAIT_BITSET`
count as contended after the waiter and its blocked state are published.
An immediate `EAGAIN` or `ETIMEDOUT` counts as uncontended. A successful
`WAKE` or `WAKE_BITSET` counts as contended if it woke at least one waiter.
Pending calls and other outcomes have their own counts. The window includes
guest activity while `bprof` runs the row. Its futex entries have a fixed
capacity and a separate overflow count. Normal kernels compile out the
capture, including the buffer and each call site.

## Profile result

`futex-attrib-profile-20261206` ran `compile.yes-dev-box` once on ARM64 at
`fb6fff3f4`. The syscall total and attribution total both read **32,417**.
All calls completed. The futex buffer, image table and name table dropped
zero records. Nine calls had no executable mapping to resolve. The staged
`libc.so` used for the named callers has SHA-256 prefix `47561953af4f`.

There were 10,534 waits (32.50%) including seven `WAIT_BITSET` calls. Of
those, 1,239 queued and 9,295 returned immediately. Of 21,883 wakes (67.50%),
1,227 woke at least one waiter and 20,656 woke zero. The five callers below
account for 31,849 calls (98.25%).

| Caller in `libc.so` | Calls | Share | Wait queued / immediate | Wake positive / zero |
|---|---:|---:|---:|---:|
| `alloc_cache::refill` | 16,064 | 49.55% | 690 / 5,336 | 392 / 9,646 |
| `alloc_cache::drain_or_put` | 9,573 | 29.53% | 237 / 2,874 | 597 / 5,865 |
| `pthread_rwlock_unlock` | 3,136 | 9.67% | 0 / 0 | 0 / 3,136 |
| `realloc` | 2,771 | 8.55% | 95 / 980 | 27 / 1,669 |
| `pthread_mutex_unlock` | 305 | 0.94% | 0 / 0 | 31 / 274 |

The three named allocator sites account for **28,408 calls (87.63%)**.
Each uses the allocator's private `OWNER` futex. `Guard::acquire` marks
the owner word with `WAITERS` on its slow path and carries that bit across
acquisition after contention. `Guard::drop` wakes one if the word carried
the bit. The 17,180 empty wakes at those three sites are 53.00% of all calls
in this sample. The condvar signal and broadcast sites together made 195
wakes (0.60%).

The Rust fork trace leads from std's Unix mutex, condvar and parker backends
to the corresponding libc primitives. Its `RwLock` selects the Unix queue
backend in `library/std/src/sys/sync/rwlock/mod.rs`. The measured rwlock SVC
is libc's `pthread_rwlock_unlock` broadcast (`val = UINT32_MAX`). Caller
attribution for that broadcast stops at the libc site.

## Recommended follow-ups and call budgets

Start with allocator central-lock traffic. Use the existing
[`BREENIX_MALLOC_STATS`](../abi/libc-abi.md#breenix_malloc_stats-why-calls-took-the-central-heap)
counters to establish refill and drain reasons for this row, and use the
attribution counter to judge whether a change reduces each site. The
estimates below keep every measured wait and productive wake and remove
the measured empty wakes at that site. They are targets for the same
sample's work mix. Waiter registration can race with kernel queue entry,
so actual reductions may be smaller. A userspace change also needs to
preserve wakeup and object-lifetime ordering.

| Caller | Path and recommended change | Expected calls per sample |
|---|---|---:|
| `alloc_cache::refill` | `malloc` and `calloc` use `take_cached`; a miss enters `refill` and acquires `OWNER` while finding or mapping an arena and reserving a batch. Reduce the number of central acquisitions by tuning refill batches for hot classes if the cache counters confirm bin misses. Tie `OWNER` wakes to outstanding wait attempts. | 6,418 |
| `alloc_cache::drain_or_put` | `free` uses `put_cached`; a full or unavailable local cache, or a larger run, takes `OWNER` to return entries or retire an arena. Batch returns by class and apply the same `OWNER` waiter accounting to both drain exits. | 3,708 |
| `pthread_rwlock_unlock` | Release updates reader or writer state, advances `sequence`, then broadcasts unconditionally. Track both reader and writer wait intent while holding the rwlock's gate and suppress broadcasts when no waiter has registered. | 0 |
| `realloc` | `malloc.rs` calls `alloc_cache::resize` for an arena block; a slot-count change takes `OWNER` while returning cached reservations and resizing the run. Apply the `OWNER` change here too and keep arena-local resize work off the shared lock where possible. | 1,102 |
| `pthread_mutex_unlock` | `plain_take` carries `WAITERS` through a contended acquisition and release wakes while the bit is set. Track outstanding slow-path wait attempts for normal mutexes so a past contender alone does not cause a wake. | 31 |

Eliding these five sites' empty wakes would save 20,590 calls (63.52%) and
leave about 11,827 in the measured mix. The allocator sites alone would
save 17,180 calls under the same assumption. The 1,712 calls from the
earlier Linux sample remain the historical comparison.

## Paired timing

The unprofiled ARM64 rig ran `compile.yes-dev-box` in three paired rounds
of five samples per guest in each leg. Each leg booted its own Linux guest.
All 15 samples succeeded on each guest. The rig's paired median uses the
three matched round ratios. The 95% percentile interval resamples those
three ratios with replacement and enumerates all 27 draws.

| Leg | Breenix commit | Paired median (Breenix/Linux) | 95% bootstrap interval |
|---|---|---:|---:|
| Detached `origin/main` | `75f6fb88d` | 1.399× | [1.284, 1.460] |
| Attribution branch | `c3603ee5a` | 1.427× | [1.417, 1.477] |

The intervals overlap, so the row shows **no change**. Vigil holds the
`futex-attrib-before-20261206` and `futex-attrib-after-20261206` series,
each with `-breenix` and `-linux` records.

**Deviation.** The single profile used `fb6fff3f4`, and the timing legs
used updated trees because #3596 merged after the profile.

The profiled and unprofiled ARM64 kernels and the x86-64 release kernel
built with zero new warnings. The ARM64 baseline and branch both emitted
the pinned toolchain's Rust `core` future-compatibility notice. Both
unprofiled release binaries omit the futex profile symbols. The profile
report and rig host tests passed 16 cases.
