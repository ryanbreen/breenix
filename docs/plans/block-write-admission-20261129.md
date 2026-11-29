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

The retry leaves a contender runnable. A higher-priority writer and a
lower-priority owner pinned to the same CPU can therefore encounter a
priority inversion. The host fixtures model the owner running and do not
measure scheduler latency.

## Verification

The AHCI host model forces a busy port and refuses registration of an
allocating waiter before driving the production write entry point. The VirtIO
MMIO model holds an overlapping range and both of its chain slots, frees room at
successive waits, and checks the resulting device write and sector contents.
The models inject refusal at the wait API and model hardware completion.
Validation is host-only under DEV-30.
