# Watchdog status, setting the RTC, and the RTC alarm

Kernel wave 2 lane 4 (ruling DEV-640(3)): needs K63, K79, and K62. K31 (the PC speaker) is not in this wave.
The clock's sysfs folder, the rest of K62, came with ruling DEV-670.

| Need | State | What a caller gets |
|------|-------|--------------------|
| K63 watchdog status | Real | `WDIOC_GETSUPPORT`, `WDIOC_GETSTATUS`, `WDIOC_GETBOOTSTATUS`, and `WDIOC_GETTIMELEFT` on `/dev/watchdog`, and `/sys/class/watchdog/watchdog0/` |
| K79 root sets the RTC | Real on x86 metal and ARM64 QEMU | `RTC_SET_TIME` on `/dev/rtc0` (in since October); this lane adds its guest case. Parallels and VMware return EIO until their catch-up |
| K62 RTC alarm | Real for set, read, enable, and disable; suspend is a stub (ENOENT) | `RTC_ALM_SET`, `RTC_ALM_READ`, `RTC_WKALM_SET`, `RTC_WKALM_RD`, `RTC_AIE_ON`, and `RTC_AIE_OFF` on `/dev/rtc0`, and `/sys/class/rtc/rtc0/`. There is no `/sys/power/state` (ENOENT), so rtcwake's `mem`, `disk`, `standby`, and `freeze` modes cannot be requested |

## Sources

- watchdog(4) and the kernel's watchdog API document ("The Linux Watchdog driver API") for the requests and the
  `WDIOF_*` flags' meanings; the kernel's sysfs-class-watchdog ABI document for the sysfs files.
- The kernel's sysfs-class-rtc, sysfs-dev, and sysfs-devices-power ABI documents for the clock's folder. A
  read-only look at a Linux 6.8 host's folder settled the file modes and the empty `wakealarm`.
- rtc(4) for the update interrupt and what a read gives, the alarm requests, struct rtc_time, and struct rtc_wkalrm; ctime(3) for struct tm's origins.
- The request numbers, `struct watchdog_info`'s layout, and the `WDIOF_*` values are interface facts from the
  published ABI headers linux/watchdog.h and linux/rtc.h. The rust-lang libc crate (0.2.192) binds 0 of the
  10 request numbers. ioctl(2) gives the encoding.
- The Motorola MC146818A data sheet for the divider chain's reset, and the PC RTC's alarm bytes (0x01, 0x03, 0x05), the don't-care code,
  register B's alarm interrupt enable, and register C's alarm flag.
- The ARM PrimeCell RTC (PL031) technical reference manual, DDI 0224, for the match, interrupt mask, raw
  interrupt status, and interrupt clear registers.
- Intel 300641-004US for the 6300ESB watchdog's timeout status bit, which survives the reset it causes.

## Watchdog status (K63)

`kernel/src/fs/devfs/watchdog_state.rs` holds the rules and `watchdog.rs` the device.

| Request | Answer |
|---------|--------|
| `WDIOC_GETSUPPORT` | `options`: `WDIOF_SETTIMEOUT`, `WDIOF_MAGICCLOSE`, and `WDIOF_KEEPALIVEPING`, plus `WDIOF_CARDRESET` when the backend is the Intel 6300ESB. `firmware_version` 0. `identity` `Intel 6300ESB timer` or `Breenix software timer` |
| `WDIOC_GETSTATUS` | `WDIOF_KEEPALIVEPING` when a keepalive (open, a write, `WDIOC_KEEPALIVE`, or `WDIOC_SETTIMEOUT`) arrived since the last `WDIOC_GETSTATUS`, else 0. Breenix has no temperature, fan, or power sensors behind the watchdog, so no other flag is ever set |
| `WDIOC_GETBOOTSTATUS` | `WDIOF_CARDRESET` when the 6300ESB's latched timeout indication was set when the kernel discovered the device, else 0. The bit says that a timeout happened before discovery; it does not say which reset started this boot. The software timer keeps no record across a reset, so it reports 0 and does not offer the flag |
| `WDIOC_GETTIMELEFT` | Whole seconds left on the `/dev/watchdog` deadline, rounded down |

As before, the requests other than `WDIOC_GETSUPPORT` and `WDIOC_GETBOOTSTATUS` fail with EIO once the timer
has run out. Requests other than these seven fail with ENOTTY.

`/sys/class/watchdog/watchdog0/` describes the same timer without opening it, since an open arms it:

| File | Contents |
|------|----------|
| `identity` | The `identity` string |
| `state` | `active` while the `/dev/watchdog` deadline runs, else `inactive` |
| `status` | `WDIOC_GETSTATUS`'s flags in hexadecimal (`0x0`, `0x8000`). Reading the file does not clear the keepalive flag |
| `bootstatus` | `WDIOC_GETBOOTSTATUS`'s flags in decimal |
| `timeout` | The timeout in seconds |
| `timeleft` | The seconds left while active; `0` while inactive (a Breenix choice) |

Each file is mode 0444. On x86 the kernel looks for the 6300ESB at the first open of `/dev/watchdog`, so until
then the files describe the software timer.

`state`, `timeout`, `timeleft`, and `WDIOC_GETTIMELEFT` describe the timer that `/dev/watchdog` arms. On ARM64
the 6300ESB also carries the kernel's own health deadline, so the device stays armed after a magic close, and it
can reset the machine before `timeleft` runs out if the kernel stops completing health rounds.

## Setting the RTC (K79)

`RTC_SET_TIME` takes a UTC struct rtc_time from 2000 to 2099. Only euid 0 may set it (EPERM), and a date that
does not exist is EINVAL. The PC RTC keeps its data and hour modes. The write also starts its second: the
divider chain is held in reset meanwhile, so the clock counts on half a second after the write (MC146818A), and
a caller sets a second when half of it is over. hwclock(8) does so for a clock with the name `rtc_cmos`. On ARM64 QEMU the PL031's load register is
written. The persistent ARM64 VMs return EIO until their firmware clocks are caught up.

`RTC_PARAM_GET` answers for `RTC_PARAM_FEATURES`, the bits of what this clock can do, and EINVAL for the
parameters that it does not have. `RTC_VL_READ` is ENOTTY, since no clock here tells of a low voltage. settimeofday(2)
keeps the time zone that hwclock(8) gives it with `--systz`, and gettimeofday(2) gives it back. The first
zone of a start that comes without a time moves the kernel's clock by it, for a hardware clock in local time.

## A new second (RTC_UIE_ON)

`RTC_UIE_ON` makes `/dev/rtc0` readable at each new second of the clock, for that open of it and what is
duplicated from it, until `RTC_UIE_OFF`. A read(2) waits for one and gives an unsigned long, or an unsigned int to a
shorter buffer: `RTC_IRQF | RTC_UF` in the low byte, and above it how many seconds began since the last read.
O_NONBLOCK gives EAGAIN instead of a wait. While both this and the alarm are off a read is EINVAL, and a read that
waits ends with EINVAL when the last of them is turned off. Setting the clock is no new second. Breenix takes no interrupt from the clock, so a reader that waits looks at it each millisecond
(`kernel/src/time/rtc_tick.rs`), and a clock that nobody waits for is not looked at. On Parallels and VMware
both requests are EINVAL.

## The alarm's interrupt

While the alarm interrupt is on (`RTC_AIE_ON`, or `RTC_WKALM_SET` with `enabled`), a read(2) of `/dev/rtc0` waits for
the alarm, and poll(2) and select(2) say when it has come. The low byte is `RTC_IRQF | RTC_AF`, with `RTC_UF` as well
when a second began since the last read, and above it is the number of both. The alarm is the clock's, so each open of
the device is told of a match once, however many processes read it, and only of those after it was opened. A match
that nobody has read waits, also one that came before the alarm was turned off or set anew, and what matched while the
alarm was off is nobody's. An update and a match that both wait are one record, for one of the readers that share an
open. This too is a look at the clock each millisecond while somebody waits, and none otherwise. `rtcwake -m on` waits so.

A readv(2) takes one such number and spreads its bytes over the buffers. `/proc/driver/rtc` has the clock's time and
date, the alarm's, and whether the alarm is on and has matched.

## The clock after the computer slept

While a computer sleeps, a virtual machine's processors stand still, and so do CLOCK_MONOTONIC and CLOCK_REALTIME.
QEMU's PL031 follows the computer's own clock (`-rtc base=utc`). On such a machine init wakes once a second and
counts the seconds that began on `/dev/rtc0`, as above. When two or more of them are missing from CLOCK_MONOTONIC, the
machine slept, and init moves CLOCK_REALTIME forward by as much with one `adjtimex(2)` step (`ADJ_SETOFFSET`), which
keeps the rate that network time found. So the time is right to about a second, one second after the computer wakes.
CLOCK_MONOTONIC stays as it is and never goes back. A program that sets either clock is no sleep, and neither is a
sleep of less than two seconds. The rule is `userspace/programs/src/init_slept.rs`. A PC's clock (`rtc_cmos`) is not
watched, since such a machine runs Breenix itself and has no sleep states.

## The RTC alarm (K62)

`kernel/src/time/rtc_alarm.rs` holds the rules, `rtc.rs` the hardware, and `syscall/ioctl.rs` the requests.

- Reading the alarm (`RTC_ALM_READ`, `RTC_WKALM_RD`) is open to anyone who can open `/dev/rtc0`. Setting it
  (`RTC_ALM_SET`, `RTC_WKALM_SET`, `RTC_AIE_ON`, `RTC_AIE_OFF`) is root's only: anyone else gets EPERM. The six
  alarm requests and `RTC_SET_TIME` take one lock in turn, so each setter checks, programs, and checks again
  without another setter in between, and a reader sees the alarm before or after a change, not during one.
- `RTC_ALM_SET` sets the hour, minute, and second. On the PC RTC a field may be -1, the hardware's don't-care
  code, as `RTC_ALM_READ` reports one. It leaves the interrupt enable as it was.
- `RTC_WKALM_SET` sets the full date and the enable together. An enabled alarm must lie after the clock's
  current time, and on the PC RTC less than 24 hours ahead, since that clock's alarm keeps a time of day only. The
  PL031 holds a 32-bit count of seconds. An alarm the clock cannot hold, a date that does not exist, or a date
  outside 1970 to 2105 (whole years the PL031's count reaches) is EINVAL. A disabled alarm needs only a valid
  date, and the PC RTC keeps only its time of day. An enabled alarm is checked against the clock again once it is
  programmed: if it is now out of reach (its time passed, or the PC RTC's day was exceeded) it is disabled and
  the request is EINVAL, and if the clock cannot be read it is disabled and the request is EIO.
- `RTC_AIE_ON` and `RTC_AIE_OFF` change only the interrupt enable and do not read the clock or wait for the
  clock's update cycle, so turning an alarm off does not depend on either.
- The PC RTC's alarm bytes are moved in register A's quiet window: straight after its update-in-progress flag
  reads clear, with interrupts masked and the CMOS lock held, and the lock released between attempts. Each attempt
  is timed with the TSC, and one that took the window's 244 us or more is repeated; each transfer here is safe to
  repeat. A new time is written in one window: the seconds byte takes a value that no clock shows, a match of the old
  alarm is counted for the readers and cleared, a day-of-month qualifier in register D that firmware may have left is
  cleared, and the bytes are written, the seconds last, and read back. So an update that falls into an attempt that took
  too long finds the whole old alarm, one that matches nothing, or the whole new one, and never a mix.
  An interrupt that is on and stays on is not turned off for this, so no reader is told that the alarm is off;
  one that is off is turned on last. An attempt that finds no window within 3 ms, or whose bytes differ, starts the
  next of three. After three failed attempts the request is EIO: the alarm is unchanged when no attempt began
  writing, and otherwise its interrupt is left off. A read takes two windows and reports the bytes only when both
  agree. The alarm code writes a bare register number to the index port 0x70, as the calendar reads do, and does not
  read the port.
- `RTC_ALM_READ` and `RTC_WKALM_RD` report the alarm's time. On the PC RTC that is the first moment at or after
  now that matches the alarm bytes; if a byte holds the don't-care code, or register D holds a day-of-month
  qualifier, that field (for a qualifier, the date) reads -1. On the PL031 it is the match register, which may lie
  in the past. `enabled` is the interrupt enable.
- `pending` is 1 when an enabled alarm has matched, and it stays 1 until the next request that sets, enables, or
  disables the alarm, on both clocks. Each of those requests clears the match: on the PC RTC by reading register
  C (which also clears its periodic and update flags) and clearing Breenix's latch, on the PL031 by writing its
  interrupt clear register. Of the read requests only `RTC_WKALM_RD` reads register C, and only while the alarm
  is enabled; the latch keeps the match for later reads.
- Breenix takes no RTC interrupt. The I/O APIC input stays masked on x86, and Breenix enables no GIC input for
  the PL031, so an alarm only sets its flag, which a reader that waits looks at. Breenix does not set the ACPI RTC wake enable (`RTC_EN`) and does
  not change what firmware left there. <!-- claim-lint:ok: kernel/src/arch_impl/x86_64/ioapic.rs init masks each pin; no kernel source names PM1 enable or the PL031 SPI -->
- On Parallels and VMware the six alarm requests are EINVAL until the firmware clock catch-up.

### /sys/class/rtc/rtc0

The folder describes `/dev/rtc0`, and is there when the device is. Each file is mode 0444.

| File | Contents |
|------|----------|
| `name` | `rtc_cmos` for a PC's clock, the name that hwclock(8) knows it by. `pl031` and `uefi` are a Breenix choice, and say what the time is read from |
| `dev` | The device's numbers, `254:0` |
| `date`, `time`, `since_epoch` | The clock's time now: `YYYY-MM-DD`, `hh:mm:ss`, and seconds since the epoch |
| `hctosys` | `1` when the system clock was set from this clock at boot, else `0` |
| `wakealarm` | When the alarm will next match, in seconds since the epoch. Empty when the alarm is off or, on the PL031, when its match has passed. Missing on a clock with no alarm Breenix drives |

- A clock that cannot be read fails the read with EIO. So does `wakealarm` when the alarm is on but a don't-care
  byte or a day-of-month qualifier leaves it without one date.
- Reading `wakealarm` does not read register C, so it does not clear a match.
- `wakealarm` is read-only here, where the ABI document has it writable: opening it for writing is EROFS
  for root, and EACCES for a user, whom the file's mode refuses first. The alarm is set through the requests
  above, as rtcwake does.
- There is no `device/power/wakeup`. By the sysfs-devices-power document that file is not present for a device that
  cannot wake the system from a sleep state, and Breenix has no sleep states. rtcwake reads it only for the modes
  that sleep or power off, and stops there. Its `no`, `show`, and `disable` modes work.
- rtcwake holds the clock with open(2)'s `O_PATH`, checks its number against `dev`, and opens the held device through
  `/proc/self/fd`. The kernel used to refuse that open for a device in `/dev` with ENXIO. It is now an open of the held device, with that
  device's own permission check and effects. Disk nodes held this way are still refused.

## Tests

- `tools/devtime-host-tests`: the request numbers, struct layouts, support flags, the keepalive flag, time left
  and state, calendar conversion, the next time of day, which alarms each clock can hold, the PC RTC alarm
  bytes in each data and hour mode, and the change of that alarm, which loses no match.
- `tests/rtc_cmos_test.rs`: the word that a read of `/dev/rtc0` gives for a new second, for the alarm, and for both, that
  each open gets a match once, however many wait and whoever reads, and that a read with both interrupts off is EINVAL.
- `tools/regular-read-host-tests`: readv(2) of the clock takes one number for all its buffers.
- `tools/sysfs-host-tests`: `k63_watchdog_class_files`, `k62_rtc_class_files`, and
  `k62_rtc_class_without_a_time_an_alarm_or_a_clock`.
- Guest cases in the users suite, selected together as `--case devtime-needs`: `proc-dev/watchdog-status`,
  `proc-dev/rtc-set-time`, `proc-dev/rtc-seconds`, and
  `proc-dev/rtc-alarm`. Each case reads what it will change in the case process,
  runs its checks in a forked child, and then puts that state back from the case process and checks the final
  state. The clock case fails if the child left the clock moved; the watchdog and alarm cases' children leave
  their last test setting for the case process to replace. The watchdog case runs only when the watchdog is
  inactive; the case process opens it, writes the magic `V` (feeding the timer between failed writes), lets the
  child run its requests on the inherited descriptor, and puts the timeout back and closes it itself.
  The clock case steps the clock only inside 2000-2099 and with no alarm enabled, and puts it back within 2
  seconds of its own time. The alarm case changes only an alarm that is off and whose date reads in full (a
  don't-care byte and a register D qualifier both read as date -1, and a qualifier could not be put back),
  enables one only for an instant and only for a time ahead, and does not ask for suspend. On a persistent ARM64
  VM's firmware clock the cases check the documented EIO and EINVAL answers.
- `proc-dev/rtcwake`, selected by that name: the clock's folder against `RTC_RD_TIME` and stat(2), the open of a
  held device, and rtcwake's `show`, `no`, and `disable` modes with an alarm an hour ahead. It leaves the alarm off
  at the time it found, as `rtc-alarm` does.
