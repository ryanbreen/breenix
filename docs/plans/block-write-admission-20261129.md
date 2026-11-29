# Block write admission under DEV-93(3)

[Critical C3 on #3362](https://github.com/ryanbreen/breenix/pull/3362#issuecomment-7255161312)
traces an AHCI port-waiter allocation refusal to an abandoned BreenFS
publication. The VirtIO PCI and MMIO range and chain waits and the NVMe
controller gate also allocate when a writer has to wait. Flush uses the same
allocation-free admission path as write.

## Implementation details under DEV-39(2) and DEV-71

- AHCI reserves 32 software waiter and completion records per port in static
  storage and initializes them during port setup because the command-list
  width is 32 and the existing command tables and DMA buffers have a separate
  limit. The current command engine issues through slot 0.
- Contended writes use the scheduler's interrupt-driven retry with the caller's
  baseline released because the general event queue grows on registration and
  a timed park can also grow the scheduler's timer heap. The retry can resume
  at the next interrupt, at which point the driver checks its slot or range
  again. AHCI rechecks its existing admission deadline before waiting again.
- VirtIO retains its fixed range table, flush turn and chain pool, and NVMe
  retains its single owner and controller DMA page.

## Review hold

`retry_pause` leaves the waiting writer runnable. On a shared CPU, a
SCHED_FIFO or SCHED_RR writer can stay ahead of a SCHED_OTHER owner in the
scheduler's rank order, preventing the owner from releasing the resource.
AHCI can then return its five-second admission timeout, and the VirtIO and
NVMe admission loops have no deadline. Replacing this retry with a sleep on
preallocated slot state requires deciding how admission waiters are stored
and linked into the park path under DEV-39(2). PR #3368 remains draft
pending that coordinator ruling and a deterministic check of the two
priorities.

The pre-existing completion deadline insertion can grow the scheduler timer
heap after the I/O is submitted and remains tracked in
[#3369](https://github.com/ryanbreen/breenix/issues/3369).

## Verification

The AHCI host model forces a busy port and refuses registration of an
allocating waiter before driving the production write entry point. The
VirtIO PCI and MMIO cases hold an overlapping range and both chain slots,
release them at successive waits, and verify the device write and its bytes.
The NVMe fixture starts with a held gate because the private lock signature
changed, so the same case can drive the production write entry point on both
trees and verify the submitted command, its payload, and CQ retirement.
The models inject refusal at the admission wait API and let the current
owner run at fixed points. The scheduler interleaving remains open under the
review hold. Validation is host-only under DEV-30.
