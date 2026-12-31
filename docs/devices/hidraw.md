# Raw HID devices: /dev/hidraw

A USB HID device that is no keyboard and no mouse, such as a security key, has a node `/dev/hidrawN` while it is
plugged in. A program reads and writes the device's own reports there. The kernel does not look into them.

The kernel's hidraw document (Documentation/hid/hidraw) has the interface. This page has what Breenix does with it.

| Call | What it does |
|------|--------------|
| read(2) | Gives the next report, with its number first if the device numbers its reports. What does not fit into the buffer is lost. Waits for a report, or fails with EAGAIN if the file is nonblocking |
| write(2) | Sends one report. Its first byte is the report's number, and 0 for a device without numbers, which is not sent it. The report goes to the interface's interrupt-OUT endpoint, or by a Set_Report request if it has none. The call returns once the device has it. While 32 reports wait for the device it waits for room, or fails with EAGAIN if the file is nonblocking |
| poll(2) | POLLIN when a report waits, and POLLOUT when there is room for one to send |
| HIDIOCGRDESCSIZE, HIDIOCGRDESC | The report descriptor's size, and the descriptor |
| HIDIOCGRAWINFO | The bus (USB), the vendor, and the product |
| HIDIOCGRAWNAME, HIDIOCGRAWPHYS, HIDIOCGRAWUNIQ | The names of the maker and the product, the place of the device, and its serial number. Each is cut to the room that there is, and the call returns how many bytes it gave |

Each open file gets every report that comes from its open on, and 256 of them can wait in it. The next ones are lost.

A write fails with EINVAL if it is empty or has more than 4,096 bytes of a report, with EIO if the device refused it,
and with ETIMEDOUT if the device did not take it within five seconds or its turn did not come within ten. When a device
does not take a report in time, the others that wait for that interface fail with ETIMEDOUT as well, and so does each new
one, until the interface sends a report. Ten seconds after each failure one more report is tried, and once the device
takes it, the interface is as before.

Each endpoint has one report at a time. Interfaces without an endpoint of their own share the device's control endpoint
and take turns there. The worker that serves the USB controller does not wait for a report, so a slow device holds up no
other. One wait is left: a request to the same device by its control endpoint, such as a keyboard's lights, first waits up
to three seconds for the report that is there.

**Pulling the device out.** The node goes at once. A file that is still open fails with ENODEV for every call, poll(2)
gives POLLERR and POLLHUP, and a call that waits ends. The next device may get the same number, and an old file is
never one for it.

**Which interfaces have a node.** Each interface of a device is looked at by itself, by its report descriptor. One with a
keyboard, a keypad, or a keyboard's other keys has none, because a program that reads it would read what is typed. A
mouse has none either. A tablet has one, and moves the pointer all the same. So a security key that also types has a node
for its FIDO interface alone. An interface whose descriptor cannot be read to its end has no node. One that cannot be set
up is left out, and one whose endpoint fails again and again loses its node. The device's others go on.

**Who may open one.** The nodes are root's, mode 0600. The owner of the seat, who is the user at the desktop
([the users design](../users/design.md)), may open them too, as with `/dev/sound`. Nobody else may, so a user who is
logged in over SSH cannot use a security key at the machine. When the seat goes to another, the files that its last
owner opened fail with ENODEV.

**In sysfs.** `/sys/class/hidraw/hidrawN` links to the node's directory, whose `device` leads to the device's, with
`report_descriptor` and `uevent` ([sysfs](../fs/sysfs.md)).

## Limits

- 16 devices at once.
- No requests for feature and input reports (HIDIOCSFEATURE, HIDIOCGFEATURE, and those of Linux 5.11).
- A device behind a USB hub is not seen, as with every USB device.
- An interface whose reports are longer than 1,024 bytes is not used.

## Tests

`tests/hidraw_shape.rs` has which interfaces get a node, how long their reports are, who is woken for one, and what
becomes of the reports for a device that never answers.
`tools/sysfs-host-tests/src/hid.rs` has the files in sysfs. No suite's machine has a USB device. By hand, an ARM64 QEMU
machine with `-device qemu-xhci,id=xhci` takes a tablet with QMP's
`device_add` (`{"driver": "usb-tablet", "id": "tab", "bus": "xhci.0"}`), and `device_del` pulls it out.
