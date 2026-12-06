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
