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
- A waiter that a release did not choose stays linked. A kill that may not
  end its wait still wakes it, and it publishes itself blocked again under
  the list lock, at the same place.
- The waiter unlinks before returning to the driver's admission check.
  Kill custody protects the stack until cleanup, and a selected waiter
  that is canceled passes the wake to the next writer.

## A kill while a writer waits

One rule holds for each wait that a killed thread can meet:

- A wait that a kill may not end holds a kill-custody section while it
  sleeps. The scheduler refuses to block a killed thread that is in no
  section but its syscall's, so without one the wait would spin.
- A wait that a kill may end asks only about the sections outside its own
  (`KillCustody::kill_ends_wait`).

The admission wait is of the second kind. A plain writer that is killed
leaves the queue at once, passes its turn on, and gets
`BlockError::KillClaimed`, which is no answer from the disk. A writer inside
an outer section keeps its place and sleeps there.

A file system opens that section for each write and flush it asks for:
BreenFS through `block::held`, which wraps the disk at the mount, and ext2
in its `MountDevice`. A journal entry has its place, a commit its
generation, and a dirty page its extent before the write starts, so the kill
takes effect after the request. An error the mount sees from a write is then
the disk's own, and still latches it. A write to a device node has no such
section.

The waits of the first kind are the block cache's, an uninterruptible
sleeping lock's, an uninterruptible completion's, and a page fault's fill:
a fault in user mode has no syscall around it, so a kill could take its
thread while it slept with a mount's lock or a disk's queue
(`FaultSteps::held_step`).

## Implementation details under DEV-39(2)

- AHCI keeps the four existing tracked completion records per port because
  only those entries can be observed by the interrupt path. Admission uses
  the stack nodes in the per-port list.
- A woken AHCI writer that leaves admission without taking the port passes
  the wake on while the port is free (DEV-96(2)). This covers a refusal, a
  CPU with neither the controller interrupt nor a completion poller
  (`CompletionNotReady`), and the deadline below. Without it, a second
  writer slept with the port free until unrelated I/O on that port.
- AHCI rechecks the five-second write-admission deadline on wake and passes
  on the wake if it times out with the port free. Expiry alone does not wake
  the writer because registering a scheduler deadline can grow the timer
  heap. A blocked writer therefore depends on an owner release to report
  expiry.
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

A second AHCI case (DEV-96(2)) parks two writers on a port with no
controller interrupt. The first is woken on a CPU without a poller, or in a
context that is refused, and leaves. The case checks that the second writer
is woken and completes. It fails on #3368's merge commit.

The VirtIO PCI, MMIO and NVMe models compile the production
`drivers/block_wait.rs` against `tests/fixtures/block_wait_host.rs`. That
fixture gives each simulated thread its own park word, and a sleep fails
unless the thread was woken before it returns. A deleted wake therefore fails
a case instead of falling back to a retry.

- The VirtIO write case has a writer sleep three times. The first sleep ends
  when a flush queued ahead of it is killed and gives its turn back. The
  second ends when the held range is released. The third ends when a writer
  on other sectors retires a chain through the driver.
- Two stop cases park one writer on a chain and one on the held range. Then
  they stop the queue, either through the abandoned-wait stop or through a
  used ring whose index runs past the chains published. Both writers must
  be woken to return the device error.
- The NVMe model releases its gate and wedges it, one case each.
- Each driver has a case for a killed writer: inside a section it sleeps at
  the held range, the chain, the gate, or the port, and its write completes.
  Outside one it leaves with the kill's error.
- The AHCI model also has a killed commit's writer between two commands of
  three seconds each, with a plain writer behind it. It gets the port after
  the first. When the kill sent it to the tail, it got the port after the
  second, past the five-second deadline.

Deleting any one of these wakes makes a case fail:

- the 7 VirtIO PCI wakes other than the submit-error wake;
- the 7 VirtIO MMIO wakes other than the submit-error wake;
- both NVMe wakes;
- both AHCI write wakes.

Validation is host-only under DEV-30.

Deviation under DEV-39(2): the chain wake after a submission error
(`SubmitError::Length` or `Full`) has no case. `transfer` cuts a request into
chunks of `chain_bytes` and the write entry points validate sector lengths
before submission (`kernel/src/drivers/virtio/block.rs` `transfer` and
`validate_transfer`), so no request
through the driver API reaches that arm without corrupting engine state.
