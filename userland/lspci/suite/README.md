# PCI inventory

The daily and full sets are `-v`, `-nn` and `-k` from
[lspci(8)](https://man7.org/linux/man-pages/man8/lspci.8.html).
Breenix ships no pci.ids. Class and device codes use the empty database
format. A single `-n` selects bare numbers.

The command walks `/proc/bus/pci` and joins `/proc/breenix/pci-drivers`
by address. The latter names bound drivers only. Breenix has no module
catalog. A regular reader gets the standard header. When the capability
list continues beyond it, the command reports access denied. BAR sizes
require information outside this read-only snapshot.

## Reference

The guest suite sets `BREENIX_BUS_ROOT=.` to read the recorded filesystem
layout under its scratch directory. The default root is `/`.

The four listing outputs in `golden/ORACLE` come from `bcapture --linux`
with an empty file mounted at `/usr/share/misc/pci.ids`. For replay, use
a read-only PCI sysfs fixture in the reference container. A plain capture
against the local machine would enumerate unrelated hardware.

* Use the two configuration files from `fixtures/functions.json` as
  `config` under `/sys/bus/pci/devices/0000:<address>`. Supply the matching
  class, vendor, device, subsystem IDs and IRQ from the headers.
* Set the NUMA node to -1. Give the first function a driver link to
  `virtio-net` and single-address resource ranges at c000, fed000 and
  100001000 hex. Leave the remaining resources empty.
* Capture the default, `-nn`, `-k` and `-vnn` modes. The driver modes
  also used `-p /dev/null` to leave the module map empty. Their stdout
  and status are unchanged. The manual stderr expectation omits the
  Linux container's libkmod initialization diagnostic.

The invalid option case checks the original byte in the diagnostic.
The final blank line in verbose output belongs to the capture.
