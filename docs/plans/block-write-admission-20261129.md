# Block write admission under DEV-93 and DEV-94

[Critical C3 on #3362](https://github.com/ryanbreen/breenix/pull/3362#issuecomment-7255161312)
traces an AHCI port-waiter allocation refusal to an abandoned BreenFS
publication. The VirtIO PCI and MMIO range and chain waits and the NVMe
controller gate also used allocating wait queues. Flush shares write admission.

The interim `retry_pause` left the waiting writer runnable. A FIFO writer
pinned to the same CPU as a normal-priority owner could keep winning scheduler
decisions, keeping the owner from retiring its command and releasing its
slot. AHCI could then return an admission timeout, and VirtIO and NVMe
could wait indefinitely.

## Wait and release

- A contended writer pins a wait node on its stack. The common
  `drivers::block_wait` module links the node and publishes the thread
  blocked under the list lock. A release that races with the predicate
  recheck is seen through the list's generation. The module uses the
  existing park word and scheduler sleep with the caller's baseline
  temporarily released.
- AHCI releases its slot after retirement, including error and recovery
  outcomes. NVMe releases its gate in the owner guard's drop. VirtIO returns
  a chain on finish or on submission error. Each of these paths wakes the
  oldest blocked writer. A stopped queue wakes its waiters so they can
  return the device error. The VirtIO interrupt paths defer the wake to the
  lock holder if their try-lock fails.
- The waiter unlinks before returning to the driver's admission check.
  Kill custody protects the stack until cleanup, and a selected waiter
  that is canceled passes the wake to the next writer.

## Implementation details under DEV-39(2)

- AHCI keeps the four existing tracked completion records per port because
  only those entries can be observed by the interrupt path. Admission uses
  the stack nodes in the per-port list.
- AHCI rechecks the five-second write-admission deadline on wake and passes
  on the wake if it times out with the port free. Expiry alone does not wake
  the writer because registering a scheduler deadline can grow the timer
  heap. A blocked writer therefore depends on an owner release or another
  scheduler wake to report expiry.
- VirtIO broadcasts to range waiters on a range release because a single
  release can make multiple disjoint requests eligible. The separate
  chain queue wakes one writer per slot.
- The NVMe host fixture seeds the held gate so the same case can drive the
  public write entry point across its private lock signature change.

The timer-heap reserve for post-submission completion waits belongs to
E1-13 in [#3369](https://github.com/ryanbreen/breenix/issues/3369).

## Verification

The AHCI host model drives the production write entry point and the common
wait module against a fixed scheduler interleaving. The writer must publish
itself blocked before the normal-priority owner runs. The model retires the
owner through the production release function and checks that the writer is
woken, preserves its entry brake and interrupt mask, and writes the expected
bytes. The same harness uses `AHCI_ROOT` to select main and reproduce the
earlier waiter-allocation failure.

The VirtIO PCI and MMIO models hold an overlapping range and both chain
slots, release them at successive waits, and verify the device write and its
bytes. The NVMe model verifies the command, DMA payload and completion
retirement. Validation is host-only under DEV-30.
