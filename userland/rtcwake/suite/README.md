# rtcwake cases

The daily options are `-m -s -t -d -n -u -l`. Full coverage adds `-a -A --date
--list-modes -v -h -V`. See
[rtcwake(8)](https://man7.org/linux/man-pages/man8/rtcwake.8.html) and
[rtc(4)](https://man7.org/linux/man-pages/man4/rtc.4.html).

The reference is util-linux 2.41.5's rtcwake in the pinned Debian image
(`tools/bcapture/linux.Dockerfile`). The capture container has no real-time
clock, and no test may suspend or power off a machine, so every case either
stops at an option check or names a clock that does not exist. The suite pins
the checks and their order: a missing wake time (and `-s 0`), bad seconds,
times, dates, and modes, the mutually exclusive groups, a bad option or
missing value, and the missing clock under each way of giving the time (`-s`,
`-t`, `--date`, and none for `show` and `disable`), with `-v` and `-n`.

Every case sets `BTEST_ROOT` and `BTEST_UNPRIVILEGED`, so btest and breplay
run it as an ordinary account, as bcapture runs the reference, and the suite
is never mixed.

## Observed behavior and host tests

How rtcwake behaves with a clock was observed by running the reference in
the pinned image against a stand-in clock and sysfs tree, read as a black
box: the order of the checks (options, the adjust file, the wake time, the
clock, its wakeup file, its time), the verbose block, the arithmetic (an
alarm `-s` seconds from the clock's time plus one, less the system clock's
lead), the `wakeup from "MODE" using DEVICE at CTIME` line, the backward-time
refusal, and turning the spent alarm off after waking. The host tests
(`cargo test -p rtcwake`) drive the same code over a fake clock, sysfs, and
shutdown command, and never sleep or power off: they cover `no`, `on`, `off`,
`show`, `disable`, and the sleep modes, `-n`, `-v`, `-t`, every documented
`--date` form, `--list-modes`, a clock that may not wake the system, a missing
adjust file (which means UTC), a local clock, clock errors, and the argument
checks.

`show` and `disable` do not check the wakeup file, which the reference does:
it refuses both when the file is missing or says `disabled`. The kernel's
sysfs-devices-power document says that a device that cannot wake the system
has no wakeup file, and rtcwake(8) asks for no such file, so on a clock like
that the reference can set an alarm with `no` and can neither show it nor
turn it off. Ours can. The host test
`modes_that_do_not_sleep_need_no_permission_to_wake` holds this, and
`the_clock_must_be_allowed_to_wake_the_system` holds the check for the sleep
modes and `off`.

Before it opens the device, in every mode and in a dry run, rtcwake checks
that the device's number, following links, is the `dev` number of a clock
under `/sys/class/rtc`, and otherwise stops with `/dev/NAME: not a real-time
clock` (status 1). This is our own check, which the reference does not make:
opening another device can have effects of its own, and opening a watchdog
starts its timer (see the kernel's watchdog API documentation). rtcwake
holds the device with open(2)'s O_PATH, which does not open the device
itself, checks the held device's number, and then opens only the held
device, through its `/proc/self/fd` name, so a link changed after the check
changes nothing. Where O_PATH is missing, no device is taken for a clock. A
device that does not exist fails as the reference fails, so the
missing-device cases' goldens stand. The host test
`only_a_real_time_clock_is_opened` tries a watchdog with `show` and a dry
run, an alias of one with `disable`, and a plain file with `no`, and checks
that nothing is opened; `a_link_changed_after_the_check_is_not_followed`
moves a link between the check and the open, both ways; and, on Linux,
`the_host_opens_the_device_it_held` moves a real link from `/dev/null` to
`/dev/zero` after the hold and checks that `/dev/null` is the device opened.

The default mode, `suspend`, is written to `/sys/power/state` as given, as
the reference writes it. On Breenix, rtcwake needs the clock's wake alarm
(RTC_WKALM_SET and RTC_WKALM_RD), its `dev` file in sysfs, and, to sleep, its
wakeup file and `/sys/power/state`. Where a kernel lacks one, rtcwake reports
the error the call returned, as rtcwake(8) documents.
