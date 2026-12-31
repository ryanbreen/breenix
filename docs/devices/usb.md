# USB devices for programs: /dev/bus/usb and /sys/bus/usb

A program can talk to a USB device that the kernel does not drive, such as a reader for smart cards. It finds the device
in sysfs, opens its node, claims an interface, and sends and receives by the interface's endpoints. This is how gpg and
ssh use a card.

The kernel's USB document (Documentation/driver-api/usb/usb) has the requests, and libusb's users know them as usbfs. This
page has what Breenix does with them.

## Finding a device

`/sys/bus/usb/devices` has a link for each device, and one for each interface of its configuration. `1-2` is the device
at the controller's port 2, `1-2.4` the one at port 4 of the hub there, and `1-2.4:1.0` that one's interface 0 in
configuration 1. A device goes from the list when it is pulled out, with all that was behind it.

| In a device's directory | |
|---|---|
| `idVendor`, `idProduct`, `bcdDevice`, `version` | Who made it and what it is |
| `manufacturer`, `product`, `serial` | Its own names, each there only if the device has it |
| `busnum`, `devnum`, `devpath`, `dev`, `speed`, `maxchild` | Where it is, its node's numbers, its speed in Mbit/s, and a hub's ports |
| `bConfigurationValue`, `bNumInterfaces`, `bmAttributes`, `bMaxPower`, and others | What is set |
| `descriptors` | The device descriptor and all configurations, as the device gave them |

An interface's directory has `bInterfaceNumber`, `bAlternateSetting`, `bNumEndpoints`, `bInterfaceClass`,
`bInterfaceSubClass`, `bInterfaceProtocol`, `modalias`, and `driver`, a link to what drives it in the kernel: `keyboard`,
`pointer`, `hidraw`, or `hub`. One without that link is free for programs. The controller's own ports are no device and
have no entry.

## The node

A device's node is `/dev/bus/usb/001/NNN`, where NNN is its `devnum`. There is one bus. Reading the node gives the same
bytes as `descriptors`.

| ioctl(2) | What it does |
|---|---|
| USBDEVFS_CLAIMINTERFACE, USBDEVFS_RELEASEINTERFACE | Take an interface, and let go of it. EBUSY if the kernel drives it or another file has it |
| USBDEVFS_GETDRIVER | Who has the interface: a driver's name, or `usbfs` for a program. ENODATA for nobody |
| USBDEVFS_BULK | One transfer by a bulk or interrupt endpoint of a claimed interface. Returns the bytes that went or came |
| USBDEVFS_CONTROL | One control transfer |
| USBDEVFS_SUBMITURB, USBDEVFS_REAPURB, USBDEVFS_REAPURBNDELAY, USBDEVFS_DISCARDURB | The same without waiting: control, bulk, and interrupt. poll(2) gives POLLOUT when one has ended |
| USBDEVFS_CLEAR_HALT, USBDEVFS_RESETEP | Clear an endpoint's halt, in the device and in the controller |
| USBDEVFS_CONNECTINFO | The device's number, and whether it is slow |
| USBDEVFS_GET_CAPABILITIES | A packet of no bytes at the end (USBDEVFS_URB_ZERO_PACKET), and reaping after the device is gone |

USBDEVFS_SETCONFIGURATION fails with EPERM, and the others with ENOTTY. A file that was opened for reading alone can read,
and it can ask for the driver, the connection, and the capabilities.

**What a control transfer may ask.** One to an interface or an endpoint needs that interface. One that changes the device
as a whole needs a device of which the kernel drives nothing. Setting the address, the configuration, an interface's
other setting, a descriptor, or a test mode is refused with EPERM, because the kernel counts on what it has set. Clearing an
endpoint's halt does the same as USBDEVFS_CLEAR_HALT.

**How a transfer ends.** A packet that is shorter than the endpoint's longest one ends a transfer, and is no error. A halt
of the endpoint is EPIPE, until it is cleared. A device that sends too much is EOVERFLOW, one that does not answer as USB
wants is EPROTO, and a time limit that has passed is ETIMEDOUT. A signal ends the wait: the call returns what went until
then, or fails with EINTR. The time limit is in milliseconds, and 0 waits as long as it takes. A control transfer ends after
ten seconds at the latest, because the kernel's own requests to the device wait behind it.

**Closing the file** gives its interfaces back and ends its transfers. The next program gets an interface once nothing of
the last one runs any more.

**Pulling the device out** ends what waits and what runs with ENODEV, and so does each later call. poll(2) gives POLLERR and
POLLHUP. The URBs that have ended can still be reaped. An old file is never one for the next device.

**Who may open one.** The nodes are root's, mode 0600. The owner of the seat, who is the user at the desktop
([the users design](../users/design.md)), may open one too if it has an interface for smart cards (class 0x0b) that the
kernel does not drive, and may claim only such interfaces. So a user at the machine can use a card, and one who is logged in
over SSH cannot, as with [raw HID devices](hidraw.md). When the seat goes to another, the files that its last owner opened
fail with ENODEV, and what they had is given back.

## Limits

- A transfer has 16,384 bytes at most, and a control transfer 4,096. More fails with EINVAL.
- 64 requests of a device, those of all its programs together, can wait or run, and 64 URBs can be there without having been
  reaped. One more fails with ENOMEM. 64 files can be open on a device.
- Each endpoint has one transfer at a time. The next one begins when it has ended.
- No isochronous transfers, no signal when an URB ends, and no streams.
- A device cannot be reset by a program, and an interface has its first setting.
- Of a device with several configurations the kernel sets one, the first that it can use itself, or else the first.

- Hubs are used as USB 2.0 has them: up to five in a row, and 15 ports of each. A device that speaks only SuperSpeed is not
  seen behind one. If a hub's reports fail four times in a row, it is not used until it is plugged in again.

## How it works

`kernel/src/drivers/usb_config.rs` reads what a device says of itself and leaves out what makes no sense, such as a second
endpoint with the same address or packets of a length that its speed does not have. `kernel/src/drivers/usbfs/desk.rs` has
who holds which interface and what was asked. `kernel/src/drivers/usbfs/mod.rs` is what a program calls, and it copies the
program's bytes before a lock is taken and after it is open again. `kernel/src/drivers/xhci/programs.rs` does the transfers,
in the one thread that serves the controller. That thread starts a transfer and does not wait for it, so a slow device holds
up no other. The data goes through a buffer of the kernel's, so a device never writes to a program's memory.

## Tests

`tests/usb_programs.rs` has descriptors that lie, interfaces with one owner, transfers that are cut, a file closed in the
middle, and which control requests are refused. `tools/sysfs-host-tests/src/usb.rs` has the files in sysfs. The suite case
`bus-files` compares the node, sysfs, and `/proc/bus/usb/devices`.
