# Watchdog status, setting the RTC, and the RTC alarm

Kernel wave 2 lane 4 (ruling DEV-640(3)): needs K63, K79, and K62. K31 (the PC speaker) is not in this wave.

| Need | State | What a caller gets |
|------|-------|--------------------|
| K63 watchdog status | Real | `WDIOC_GETSUPPORT`, `WDIOC_GETSTATUS`, `WDIOC_GETBOOTSTATUS`, and `WDIOC_GETTIMELEFT` on `/dev/watchdog`, and `/sys/class/watchdog/watchdog0/` |
| K79 root sets the RTC | Real on x86 metal and ARM64 QEMU | `RTC_SET_TIME` on `/dev/rtc0` (in since October); this lane adds its guest case. Parallels and VMware return EIO until their catch-up |
| K62 RTC alarm | Real for set, read, enable, and disable; suspend is a stub (ENOENT) | `RTC_ALM_SET`, `RTC_ALM_READ`, `RTC_WKALM_SET`, `RTC_WKALM_RD`, `RTC_AIE_ON`, and `RTC_AIE_OFF` on `/dev/rtc0`. There is no `/sys/power/state` (ENOENT), so rtcwake's `mem`, `disk`, `standby`, and `freeze` modes cannot be requested |

## Sources

- watchdog(4) and the kernel's watchdog API document ("The Linux Watchdog driver API") for the requests and the
  `WDIOF_*` flags' meanings; the kernel's sysfs-class-watchdog ABI document for the sysfs files.
- rtc(4) for the alarm requests, struct rtc_time, and struct rtc_wkalrm; ctime(3) for struct tm's origins.
- The request numbers, `struct watchdog_info`'s layout, and the `WDIOF_*` values are interface facts from the
  published ABI headers linux/watchdog.h and linux/rtc.h. The rust-lang libc crate (0.2.192) binds 0 of the
  10 request numbers. ioctl(2) gives the encoding.
- The Motorola MC146818A data sheet for the PC RTC's alarm bytes (0x01, 0x03, 0x05), the don't-care code,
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
| `WDIOC_GETTIMELEFT` | Whole seconds until the reset, rounded down |

As before, the requests other than `WDIOC_GETSUPPORT` and `WDIOC_GETBOOTSTATUS` fail with EIO once the timer
has run out. Requests other than these seven fail with ENOTTY.

`/sys/class/watchdog/watchdog0/` describes the same timer without opening it, since an open arms it:

| File | Contents |
|------|----------|
| `identity` | The `identity` string |
| `state` | `active` while the timer counts toward a reset, else `inactive` |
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
does not exist is EINVAL. The PC RTC keeps its data and hour modes. On ARM64 QEMU the PL031's load register is
written. The persistent ARM64 VMs return EIO until their firmware clocks are caught up.

## The RTC alarm (K62)

`kernel/src/time/rtc_alarm.rs` holds the rules, `rtc.rs` the hardware, and `syscall/ioctl.rs` the requests.

- Reading the alarm (`RTC_ALM_READ`, `RTC_WKALM_RD`) is open to anyone who can open `/dev/rtc0`. Setting it
  (`RTC_ALM_SET`, `RTC_WKALM_SET`, `RTC_AIE_ON`, `RTC_AIE_OFF`) is root's only: anyone else gets EPERM.
- `RTC_ALM_SET` sets the hour, minute, and second. On the PC RTC a field may be -1, the hardware's don't-care
  code, as `RTC_ALM_READ` reports one. It leaves the interrupt enable as it was.
- `RTC_WKALM_SET` sets the full date and the enable together. An enabled alarm must lie after the clock's
  current time, and on the PC RTC less than 24 hours ahead, since that clock's alarm keeps a time of day only. The
  PL031 holds a 32-bit count of seconds. An alarm the clock cannot hold, a date that does not exist, or a date
  outside 1970 to 2105 is EINVAL. A disabled alarm needs only a valid date, and the PC RTC keeps only its time of
  day. If the clock reaches an enabled alarm's time while it is being programmed, the alarm is disabled again and
  the request is EINVAL.
- `RTC_AIE_ON` and `RTC_AIE_OFF` change only the interrupt enable and do not read the clock, so turning an alarm
  off does not depend on reading the time.
- Programming the PC RTC's alarm clears a day-of-month qualifier in register D that firmware may have left, waits
  for the clock's update cycle to finish before writing the alarm bytes, and turns the alarm interrupt off while
  it writes them. The alarm code writes the index port 0x70 and does not read it back.
- `RTC_ALM_READ` and `RTC_WKALM_RD` report the alarm's next time: on the PC RTC, the first moment at or after
  now that matches the alarm bytes. If a byte holds the don't-care code, or register D holds a day-of-month
  qualifier, that field (for a qualifier, the date) reads -1. `enabled` is the interrupt enable.
- `pending` is 1 when an enabled alarm has matched, and it stays 1 until the next request that sets, enables, or
  disables the alarm, on both clocks. On the PC RTC only `RTC_WKALM_RD` reads register C (which clears its flags
  in the hardware); Breenix keeps the match in a latch so a later read still reports it. `RTC_ALM_READ` does not
  read register C.
- Breenix takes no RTC interrupt. The I/O APIC input stays masked on x86, and Breenix enables no GIC input for
  the PL031, so an alarm only sets its flag. Breenix does not set the ACPI RTC wake enable (`RTC_EN`) and does
  not change what firmware left there. <!-- claim-lint:ok: kernel/src/arch_impl/x86_64/ioapic.rs init masks each pin; no kernel source names PM1 enable or the PL031 SPI -->
- On Parallels and VMware the six alarm requests are EINVAL until the firmware clock catch-up.

## Tests

- `tools/devtime-host-tests`: the request numbers, struct layouts, support flags, the keepalive flag, time left
  and state, calendar conversion, the next time of day, which alarms each clock can hold, and the PC RTC alarm
  bytes in each data and hour mode.
- `tools/sysfs-host-tests`: `k63_watchdog_class_files`.
- Guest cases in the users suite, selected together as `--case devtime-needs`: `proc-dev/watchdog-status`,
  `proc-dev/rtc-set-time`, and `proc-dev/rtc-alarm`. Each case reads what it will change in the case process,
  runs its checks in a forked child, and then puts that state back from the case process and checks it,
  failing the case if the child left anything changed. The watchdog case runs only when the watchdog is
  inactive, and its child writes the magic `V` straight after opening. The alarm case changes only an alarm that
  is off and has no date qualifier, enables one only for an instant and only for a time ahead, and does not ask for
  suspend. The RTC cases put the clock back within 2 seconds of its own time.
