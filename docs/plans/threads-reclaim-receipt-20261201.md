# threads memory/reclaimed: a kill's victim outlived its process (DEV-141(2)(4), DEV-144(2)(b))

Phase 2's second pass found `threads memory/reclaimed` failing on main cf1496f15, 167 pages short
(`~/Library/Caches/fastr-rollout/2026-12-01/phase2-report-2.md`, failure 4). The after-reading
waited its full 5 s (`settle_ms=5035`) with `receipts pending=1` and `reclaim outstanding=1`:
kernel_stacks +96, user_pages +37, page_tables +16. DEV-141(2)(4) ruled it R. DEV-144(2)(b) gave
this item a second remainder: ARM64 kernel stacks held after their thread exited.

## What the serial shows

The boot's serial (`phase2b/boot1/serial.txt`, Vigil 20261201T092616Z-qemu-69838) carries more than the
reading. Its MEMORY rows hold `receipts=1` and `kernel_stacks=608` from the threads after-reading
through ipc's two readings and terminals' before-reading, and both clear by terminals' after-reading
(`receipts=0`, `kernel_stacks=512`). During terminals the serial prints `[TTBR_GONE_K] tid=15501`,
`tid=15498` and `tid=15500`: three threads of a threads-suite process, dispatched in kernel mode, whose
process row was gone. The threads suite printed `[signal] Process 13025 (/sbin/suite-threads)
terminated by signal 9` at `signals/sigkill-threads`, whose process runs four spinning threads and is
SIGKILLed. claim-lint:ok: 3 of 3 `[TTBR_GONE_K]` lines at serial lines 7673, 7677 and 7683.

So the receipt and the three 32-page stacks were held by three threads that outlived their process,
blocked and not terminated, until something in terminals woke them.

## The cause, from the code

1. A kill claims the threads of a row together (`claim_process_threads_for_kill`), in one
   process-manager hold.
   A thread in user mode has no section open, so the claim succeeds.
2. `kill_process_now` then terminates the claimed threads (`terminate_process_threads`,
   `Thread::set_terminated`) and sends the exit kick. A claimed thread still running on its CPU keeps
   running until that CPU takes the kick.
3. In that window the thread enters a syscall. Its custody does not open (it is claimed), so
   `park_core::enter_syscall` parks it on `KILL_CLAIM_WITHDRAWN`, "for the termination to switch it
   away, or for the claim to be withdrawn". The park's publication, `block_current_for_io_publish`,
   checked `must_not_sleep` only and wrote `BlockedOnIO` over `Terminated`.
4. The kill went on to terminate, so it withdraws no claim. The thread waits until another kill's
   claim fails somewhere in the system and wakes the whole queue (`wake_kill_claim_waiters`). Its
   dispatch then finds the row gone and terminates it (`[TTBR_GONE_K]`).

Until then it is a live thread. The scheduler reaps terminated threads only, so its kernel stack
stays allocated. `any_cached_ttbr0_matches` skips terminated threads only, so its cached root holds
its process's receipt on the drain's cached-root leg. The receipt is parked and unparked, and is
not completed while the thread lives.

## The fix

`Thread::refuses_block`: true for a terminated thread, otherwise `must_not_sleep`. The block
primitives of the current thread (7 of 7: `block_current_inner`, the signal, child-exit, timer, I/O
publication and compositor blocks, and x86-64's `rq::block_current`) refuse with it, as they
already refused a thread a SIGKILL is pending for. The refused park ends as killed and
`enter_syscall` halts, preemptible. The interrupt exit switches a terminated thread out
(`park_core::exit_switch`), and the reaper frees its stack. A terminated thread that is still
running never blocks on purpose: `abandon_syscall_return`, the exit paths and the fault paths halt
until they are switched away.

## The detail

A failing reading copies each row of `/proc/breenix/frames` into SUITE_MEMORY_DETAIL. After the
receipts row, that file now writes one row per queued or parked receipt:

    receipt pid=<row> queue=pending|parked failures=<n> waits=<leg>

The leg is the first that holds the receipt, in the drain's order: `epoch cpu=<first CPU short of
the fence>`, `hardware` (the reading CPU's own root), `shadow`, `cached thread=<tid> state=<state>`,
`live-row row=<pid>`, or `nothing`. Phase 2's reading would have read
`waits=cached thread=15498 state=BlockedOnIO`. The decision and the text are in
`kernel/src/task/receipt_census.rs`; `process_task::reclaim_receipt_census` copies each queue under
its own lock and asks the cached and live-row legs after both locks are released. claim-lint:ok:
`nothing` is the row's literal word (kernel/src/task/receipt_census.rs).

## Deviations (DEV-39(2))

- Problem 2's mechanism. DEV-144(2)(b) and #3426's census named the held stack as ARM64's stale
  `kernel_stack_top`: an idle thread with no stack of its own leaving the last thread's stack named,
  since `set_kernel_stack_top` runs only on `Some`. Each idle dispatch writes the CPU's own stack top
  (`setup_idle_return_locked` and the inline fallback through `install_idle_return_sp`,
  `set_idle_stack_for_eret` on the fault paths), and an idle thread never takes the `Some`-only
  ret-based paths (`is_idle_thread_inner` excludes it). #3426's census boot
  (`heapmem/census-boot/serial.txt`) shows its 32 pages leaving with `[TTBR_GONE_K] tid=2575` during
  breengel, right after a SIGKILL: the same stuck thread as failure 4. The fix above frees it; no
  `kernel_stack_top` change is made. claim-lint:ok: 1 of 1 `[TTBR_GONE_K]` line in that serial.
- Kernel or host test. Both checks are host tests that compile the production code. The kill
  interleaving runs `claim_for_kill`, `set_terminated`, `block_current_for_io_publish` and
  `any_cached_ttbr0_matches` in a fixed order (`tests/terminated_block_refusal_test.py`), and
  `tests/reclaim_receipt_detail_test.py` checks the receipt rows. A kernel test would need a boot
  of its own, which this item's brief does not name.
- `tests/virtio_read_context_test.py` named `must_not_sleep` as the publication's predicate. It now
  names `refuses_block` and checks that `refuses_block` applies `must_not_sleep`. Its model had not
  compiled since 94d7d2bfa (`WAITER_NO_MEMORY`), so that is fixed in a commit of its own.

## Acceptance (prediction, written before the boot)

One ARM64 QEMU boot running `processes,threads` in one sequence, scored with
`scripts/suite-sequence.py score processes,threads <serial> --arch aarch64`.

- threads PASS, its memory/reclaimed included: the after-reading settles with `receipts=0` and
  `kernel_stacks` equal to the before-reading's, and no `[TTBR_GONE_K]` names a threads-suite thread
  after its DONE.
- processes no worse than origin/main. At cf1496f15 its memory/reclaimed failed 510 short on span
  growth that #3426 (A1, not merged) owns, so it may fail the same way here; its 153 other cases
  are expected to pass as at cf1496f15. claim-lint:ok: 153 of 154 processes cases passed in
  phase2-report-2.md's boot 1.
- If threads still fails, its detail rows name each receipt and its leg.

## Results

One ARM64 QEMU boot at 68cdaec7b, Vigil 20261201T152830Z-qemu-13205, 10:28:28 to 10:28:58 AM ET,
`processes,threads` in one sequence (`~/Library/Caches/fastr-rollout/2026-12-01/threadreap/accept-boot/`),
scored with `scripts/suite-sequence.py score processes,threads <serial> --arch aarch64`:

- threads PASS, 143 of 143 cases, memory/reclaimed PASS: 91476 to 91477, `receipts=0`,
  `kernel_stacks` 512 to 512, settled in 302 ms. No `[TTBR_GONE_K]` follows its DONE. The suite
  prints 7 `[TTBR_GONE_K]` lines before DONE, inside the cases that start detached threads
  (detach-many, rows-released, many-threads); phase 2's boot shows the same in-case lines.
  claim-lint:ok: 7 of 7 lines at serial lines 1705 to 1772, before DONE at line 2415.
- processes FAIL on memory/reclaimed only, 546 pages short, with 154 of 154 cases passing. #3427's
  acceptance boot (aa8c1ac4e, the same processes case) read 548 short with 154 of 154; cf1496f15
  read 510 short before #3427 rewrote fork/kill-heap. The shortfall is the span growth #3426 (A1)
  owns. claim-lint:ok: killheap/boot1/serial.txt and phase2b/boot1/serial.txt readings.
- Both after-readings had `receipts=0` (2 of 2), so the boot printed 0 receipt rows in
  this boot; `tests/reclaim_receipt_detail_test.py` checks their text.
