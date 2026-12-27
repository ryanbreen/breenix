# The clipboard shared with the Mac

In the window of the development VM ([dev-vm.md](../dev-vm.md)), Command-C in a program of Breenix and
Command-V in a program of the Mac work as they do between two programs of either, and the other way
around. Only text is carried, as UTF-8 with lines that end with LF, up to the 16 MiB that bwm's
clipboard takes. More is refused, and nothing else changes.

- **The newest copy of either side wins.** A picture or an empty clipboard on the Mac is a copy too, and
  pastes nothing.
- **The Mac's text comes only when something here pastes.** bwm learns that the Mac has a new text, and
  never what it says. It asks for the text when a paste comes and does not keep it. Pastes that wait at
  the same time share one answer.
- **A paste waits for the Mac for at most a second,** and then pastes nothing, even if the text comes just
  after. Each paste has a second of its own.
- **The clipboard is the seat's.** `/dev/host-clipboard` opens for root and for the account whose desktop is
  in front, to one program at a time, which is that account's bwm. A descriptor of an account that no longer
  has the seat reads end of file. The login screen's bwm opens no clipboard.
- **Nothing runs while nobody copies.** bwm sleeps until the port's interrupt. The Mac's side looks at the
  pasteboard's change count, not at the pasteboard, once per tick of the window.

## Where it is on

`scripts/devvm.sh start` turns it on for the default VM, which somebody works on. A VM in another
`BREENIX_DEVVM_DIR`, the boot scripts, the suites, and a VM without a window have no such device, so they
never touch the Mac's clipboard. A builder who tests the clipboard itself asks for it with
`vm-persistent.sh qemu boot --share-clipboard`, on a run that `devvm.sh` made.

The window of the default VM is called `Breenix`. Every window that a boot or test script opens is
called `Test: ` and what it tests. `scripts/qemu-arm64.py` gives that name to a boot that has none.

## How it works

QEMU has the Mac's side: `-chardev qemu-vdagent,clipboard=on` joins the pasteboard with a guest that
speaks the clipboard part of the published SPICE agent protocol, over the virtio serial port named
`com.redhat.spice.0`. Our QEMU (since b13, [qemu-gl.md](qemu-gl.md)) reads the pasteboard on a thread of its
own, answers a paste of nothing with an empty text, takes 16 MiB, and tells a guest that has just connected
what was copied before it came.

| Part | Where |
| --- | --- |
| The virtio serial port and its name (Virtio 1.2, section 5.3) | `kernel/src/drivers/virtio/serial_mmio.rs` |
| `/dev/host-clipboard`, a byte stream | `kernel/src/fs/devfs/host_clipboard.rs` |
| The agent protocol, and which copy is the newest | `userspace/programs/src/bwm/host_clipboard.rs` |

bwm speaks the protocol itself, and no agent runs beside it. So there is no program to start, stop, or
restart with a session, and none that could hold the clipboard after its desktop has gone. The kernel
moves bytes and knows nothing of clipboards. It answers the device's control messages in the calls of the
program that has the port open, and its interrupt only wakes that program.

Both sides number their copies, and count on from the highest number that they have seen. A copy that
was made before the other side's newest one came is dropped when it arrives late.

## Pasting in programs

A GET waits in bwm while the Mac is asked, so every program that uses bwm's clipboard pastes the Mac's
text with no change. Terminal sends a pasted line end as Return and drops other control characters, so that no
text can end a bracketed paste early. A shell that knows bracketed paste shows pasted lines and
does not run them.
