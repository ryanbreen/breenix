# ARM64 root-mount stack overflow (#3373)

## Cause

The saved c815da40d kernels abort on both root images after the filesystem
banner. On the same current image, ebbb15e4 mounts BreenFS and reaches
userspace. In the failing binary, fw_cfg uses register-indirect `strh`
and `ldrb`, and the virtio-blk doorbell, status and acknowledge accesses
use single-register loads and stores. The block self-test completed.

A root-bounded trace of the saved failing kernel recorded successful scalar
fw_cfg and virtio accesses. The first ISV=0 event was a write at
VA `0xffff00003fffffc0`, IPA `0x3fffffc0`, 64 bytes below guest RAM.
The trace reports the access address but omits the guest PC.

E1-15b commit 3c8e7f078 introduced the restartable generation fields
`replay_seed` and `parked` and retained a second optional Files view in
`stale_views`. The by-value mount constructor now reserves 73,696 bytes in
`BreenFs::mount_with`, up from 24,256 in ebbb15e4. Its failing prologue
subtracts `0x11000` and `0xf80` in addition to saving `0x60` bytes
of registers. The 64 KiB early stack starts directly above boot data and
translation tables. From initial SP `0xffff000040416070`, the compiled
root path places the `mount_with` frame at `0xffff000040402bd0`
inside the boot tables. The recovery prologue puts SP at
`0xffff000040400090`. That address and the abort address differ by
an exact multiple of the synchronous exception frame's 272 bytes. This
identifies `stp x0, x1, [sp]` at `0xffff000040aaab40` in
`sync_exception_handler` as the inferred terminal instruction after
recursive faults. The production ELF and trace together establish the
stack overflow without requiring a debugger.

## Fix and verification

Allocate the mount's Arc storage first, then initialize its payload there.
The lock constructor, allocation error and publication sequence retain their
existing semantics. The host check reads the linked boot stack bounds and the
actual release prologues from kernel entry through BreenFS recovery, including
the first exception frame.

DEV-39(2) deviation. The ruling's proposed MMIO accessor fix does not fit
the trace because the failing store reached the device-mapped aperture
after a stack overflow, so the fix removes the oversized mount temporary
at its source.
