# wdctl cases

The daily options are `-x -O -r -n -o -f`. Full coverage adds `-F -I -T -g -s
-p -h -V`. See [wdctl(8)](https://man7.org/linux/man-pages/man8/wdctl.8.html)
and the kernel's watchdog API.

The reference is util-linux 2.41.5's wdctl in the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). The capture container has no watchdog,
and no test may open one: opening a watchdog device starts it, and the
machine resets when nothing feeds it. So every case names a device that does
not exist, and the suite pins what wdctl does without one: the message for a
missing device and for a second one, the option checks (flag and column
names, a trailing comma, an empty column list, a bad or out-of-range timeout,
and a bad option or missing value), and the order of the governor's error
before the missing information.

Every case sets `BTEST_ROOT` and `BTEST_UNPRIVILEGED`, so btest and breplay
run it as an ordinary account, as bcapture runs the reference, and the suite
is never mixed. A watchdog's sysfs files are readable without privilege.

## Departures from the reference

This wdctl never opens the device. It reads the watchdog class files in sysfs
(`identity`, `fw_version`, `options`, `status`, `bootstatus`, `timeout`,
`timeleft`, `pretimeout`, `pretimeout_governor`, and
`pretimeout_available_governors`), found under `/sys/dev/char/MAJ:MIN` by the
device's number or under `/sys/class/watchdog`. The reference reads the same
files when it cannot open a device. Setting a timeout or a pre-timeout needs
the device open, so `-s` and `-p` are refused with `wdctl: DEVICE: cannot set
the timeout: that needs the device open, and opening it starts the watchdog`
(or `the pre-timeout`); the status is still shown, and the exit status is 1.
`-g` writes the governor's sysfs file, as the reference does, and a governor
that cannot be set, on any device, makes the exit status 1. `-I` and `-x`
leave out the governor lines with the identity, so `-x` shows the flags
rows alone.

## Observed output and host tests

The report's layout (the identity and timeout lines, the flags table with
its FLAG column at least 14 wide, `-O`'s `NAME="value"` pairs with `\x`
escapes, `-r`, `-n`, `-o`, and `-f`) was observed by running the reference
in the pinned image over a stand-in sysfs tree, read as a black box. The
host tests (`cargo test -p wdctl`) check each of these against a fake sysfs:
the default report, every flag in order, chosen columns, raw and one-line
escaping, case-blind flag names, missing files, the governors, the default
device order, a device that is no watchdog (an empty identity and ENOTTY, as
the reference reports), several devices, the refused timeouts, the governor
write, and how Linux lays out device numbers.

On Breenix, wdctl needs the watchdog class in sysfs. Where a kernel lacks it,
wdctl reports the device as one it cannot read information about.
