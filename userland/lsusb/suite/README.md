# USB inventory

The daily and full sets are `-v` and `-t` from
[lsusb(8)](https://man7.org/linux/man-pages/man8/lsusb.8.html).
Breenix ships no usb.ids or hardware database. Device strings come
from the attached hardware. Unresolved names leave empty fields.

K20 publishes USB device and configuration descriptors under
`/dev/bus/usb`. The text inventory at `/proc/bus/usb/devices` supplies
strings, speed, ports and interface drivers. K20 has direct attachments
and no root hub record, so the tree starts with a bus heading. Verbose
output decodes standard and HID descriptors. Other descriptor types
remain in hex. The command does not request live control transfers.

## Reference

The suite sets `BREENIX_BUS_ROOT=.` to read the K20 fixture under its
scratch directory. The normal root is `/`. The manual cases use the
following `bcapture --linux` observations. Image IDs are in `golden/ORACLE`.

* For `tree` and `detail`, the reference ran `lsusb -t` and `lsusb -tv`
  with an empty hardware database, an empty usb.ids and read-only USB
  sysfs records. The reference root hub had four ports. The child on
  port three used the keyboard fixture, with interface 0 bound to
  `keyboard`. Keep the child rows byte for byte. Replace the reference
  root hub and its ID with the K20 bus heading.
* Regular files alone did not enumerate through the reference USB library.
  For `bare`, `plain` and `verbose`, a private image added the binary
  umockdev package to the reference image and kept usbutils 1:018-2.
  Both udev hardware database locations were empty and usb.ids was empty.
  The capture binary was `umockdev-run`, with arguments
  `-d device -- /usr/bin/lsusb` and an additional `-v` for verbose output.
  Supply the fixture bytes as both the USB node and the descriptors
  attribute, with matching bus, address, speed and device attributes.
  The strings fixture also supplies manufacturer, product and serial.
  Additional speed probes used 1.5, 480, 5000, 10000 and 20000 Mb/s.
* Stdout preserves the reference's spaces, including empty string fields.
  The reference container also reported unavailable database and device
  ioctls on stderr. Breenix reads its own snapshots and expects empty
  stderr for well-formed devices.

The usbutils 018 observations in the review of #3900 cover two malformed
configurations. In `broken`, the interface length is 0. Verbose output
retains the device descriptor and warns about configuration 0. In `mixed`,
device 002 has a six-byte endpoint descriptor. The plain listing includes
both 002 and 005 without a warning. Both commands exit successfully.
The invalid option case checks the original byte in the diagnostic.
