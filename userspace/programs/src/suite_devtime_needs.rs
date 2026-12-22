//! Device and time cases for the users suite (kernel wave 2 lane 4): the
//! watchdog's status requests and sysfs files (K63), root setting the RTC
//! (K79), and the RTC alarm (K62).
//!
//! Sources: watchdog(4) and the kernel's watchdog API and
//! sysfs-class-watchdog documents; rtc(4); ioctl(2) for the request
//! encoding. The request numbers and WDIOF_* flags are interface facts from
//! the published ABI headers linux/watchdog.h and linux/rtc.h, which the
//! rust-lang libc crate does not bind.
//!
//! Safety on a real machine: the watchdog case writes the magic 'V' straight
//! after opening, so any exit disarms it, and puts the timeout back. The RTC
//! cases put the clock and the alarm back as they found them, enable an alarm
//! only for an instant and only for a time ahead of now, and do not ask for
//! suspend; Breenix does not set the ACPI RTC wake enable.
use super::{as_account, close, cpath, open, refused, sc, want, write_fd, Checked, A, AT_FDCWD, EPERM, O_CLOEXEC, O_WRONLY};
use super::nr;
use breenix_suite::suite::CaseResult;
use libbreenix::syscall::nr::IOCTL;

const ENOENT: i64 = 2;
const EINVAL: i64 = 22;
const O_RDONLY: u64 = 0;

/// Watchdog API requests: _IOR('W', n, int), and GETSUPPORT's struct
/// watchdog_info (40 bytes).
const WDIOC_GETSUPPORT: u64 = 0x8028_5700;
const WDIOC_GETSTATUS: u64 = 0x8004_5701;
const WDIOC_GETBOOTSTATUS: u64 = 0x8004_5702;
const WDIOC_KEEPALIVE: u64 = 0x8004_5705;
const WDIOC_SETTIMEOUT: u64 = 0xc004_5706;
const WDIOC_GETTIMEOUT: u64 = 0x8004_5707;
const WDIOC_GETTIMELEFT: u64 = 0x8004_570a;
const WDIOF_CARDRESET: u32 = 0x0020;
const WDIOF_SETTIMEOUT: u32 = 0x0080;
const WDIOF_MAGICCLOSE: u32 = 0x0100;
const WDIOF_KEEPALIVEPING: u32 = 0x8000;

/// rtc(4) requests: struct rtc_time is nine ints, struct rtc_wkalrm two
/// bytes and padding before one.
const RTC_RD_TIME: u64 = 0x8024_7009;
const RTC_SET_TIME: u64 = 0x4024_700a;
const RTC_AIE_ON: u64 = 0x7001;
const RTC_AIE_OFF: u64 = 0x7002;
const RTC_ALM_SET: u64 = 0x4024_7007;
const RTC_ALM_READ: u64 = 0x8024_7008;
const RTC_WKALM_SET: u64 = 0x4028_700f;
const RTC_WKALM_RD: u64 = 0x8028_7010;

const DOG: &str = "/sys/class/watchdog/watchdog0";
const DAY: i64 = 86_400;

type Tm = [i32; 9];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WkAlrm {
    enabled: u8,
    pending: u8,
    pad: [u8; 2],
    time: Tm,
}

#[repr(C)]
struct WatchdogInfo {
    options: u32,
    firmware_version: u32,
    identity: [u8; 32],
}

fn ioctl<T>(fd: i64, request: u64, arg: &mut T) -> i64 {
    sc(IOCTL, &[fd as u64, request, arg as *mut T as u64])
}

fn ioctl_int(fd: i64, request: u64, value: &mut i32) -> i64 {
    ioctl(fd, request, value)
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
}

fn ok(what: &str, ret: i64) -> Checked {
    want(ret == 0, format!("{what} returned {ret}"))
}

/// The watchdog's state through sysfs, with the values its requests give.
pub(super) fn watchdog_status() -> CaseResult {
    as_account(None, || {
        want(read(&format!("{DOG}/state"))? == "inactive\n", "the watchdog is inactive before the open")?;
        let identity = read(&format!("{DOG}/identity"))?;
        let fd = open("/dev/watchdog", O_WRONLY | O_CLOEXEC, 0);
        want(fd >= 0, format!("open /dev/watchdog returned {fd}"))?;
        // The magic character first: from here any close stops the timer.
        let wrote = write_fd(fd, b"V");
        let result = (|| -> Checked {
            want(wrote == 1, format!("writing V returned {wrote}"))?;
            let mut info = WatchdogInfo { options: 0, firmware_version: 1, identity: [0xff; 32] };
            ok("GETSUPPORT", ioctl(fd, WDIOC_GETSUPPORT, &mut info))?;
            let common = WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE | WDIOF_KEEPALIVEPING;
            want(info.options & common == common, format!("options {:#x} lack {common:#x}", info.options))?;
            let end = info.identity.iter().position(|&b| b == 0).unwrap_or(32);
            let name = String::from_utf8_lossy(&info.identity[..end]);
            want(format!("{name}\n") == identity, format!("GETSUPPORT names {name:?}, sysfs {identity:?}"))?;
            want(info.firmware_version == 0, "firmware_version 0")?;
            let mut boot = -1;
            ok("GETBOOTSTATUS", ioctl_int(fd, WDIOC_GETBOOTSTATUS, &mut boot))?;
            let offered = info.options & WDIOF_CARDRESET != 0;
            want(boot == 0 || (offered && boot as u32 == WDIOF_CARDRESET), format!("boot status {boot:#x}"))?;
            want(read(&format!("{DOG}/bootstatus"))? == format!("{boot}\n"), "sysfs bootstatus matches")?;

            let mut status = -1;
            ok("GETSTATUS", ioctl_int(fd, WDIOC_GETSTATUS, &mut status))?;
            want(status as u32 == WDIOF_KEEPALIVEPING, format!("after the write, status {status:#x}"))?;
            ok("GETSTATUS", ioctl_int(fd, WDIOC_GETSTATUS, &mut status))?;
            want(status == 0, format!("asked again, status {status:#x}"))?;
            want(read(&format!("{DOG}/status"))? == "0x0\n", "sysfs status 0x0")?;
            let mut unused = 0;
            ok("KEEPALIVE", ioctl_int(fd, WDIOC_KEEPALIVE, &mut unused))?;
            for _ in 0..2 {
                want(read(&format!("{DOG}/status"))? == "0x8000\n", "sysfs status shows the keepalive, twice")?;
            }
            ok("GETSTATUS", ioctl_int(fd, WDIOC_GETSTATUS, &mut status))?;
            want(status as u32 == WDIOF_KEEPALIVEPING, format!("after KEEPALIVE, status {status:#x}"))?;

            let mut before = 0;
            ok("GETTIMEOUT", ioctl_int(fd, WDIOC_GETTIMEOUT, &mut before))?;
            let mut seconds = 60;
            ok("SETTIMEOUT 60", ioctl_int(fd, WDIOC_SETTIMEOUT, &mut seconds))?;
            let mut left = -1;
            ok("GETTIMELEFT", ioctl_int(fd, WDIOC_GETTIMELEFT, &mut left))?;
            let sysfs_left: i32 = read(&format!("{DOG}/timeleft"))?.trim().parse().map_err(|_| "timeleft")?;
            let timeout = read(&format!("{DOG}/timeout"))?;
            let state = read(&format!("{DOG}/state"))?;
            let mut restored = before;
            ok("SETTIMEOUT back", ioctl_int(fd, WDIOC_SETTIMEOUT, &mut restored))?;
            want((seconds, restored) == (60, before), format!("SETTIMEOUT gave {seconds}, then {restored} of {before}"))?;
            want((57..=60).contains(&left), format!("GETTIMELEFT {left} of 60"))?;
            want((56..=left).contains(&sysfs_left), format!("sysfs timeleft {sysfs_left}, GETTIMELEFT {left}"))?;
            want(timeout == "60\n" && state == "active\n", format!("sysfs timeout {timeout:?}, state {state:?}"))
        })();
        close(fd);
        result?;
        want(read(&format!("{DOG}/state"))? == "inactive\n", "magic close stops it")?;
        want(read(&format!("{DOG}/timeleft"))? == "0\n", "nothing counts after magic close")
    })
}

fn leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn month_days(month: i64, year: i64) -> i64 {
    [31, if leap(year) { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month as usize]
}

/// Unix seconds for a UTC struct rtc_time.
fn seconds(tm: &Tm) -> i64 {
    let year = i64::from(tm[5]) + 1900;
    let mut days: i64 = (1970..year).map(|y| if leap(y) { 366 } else { 365 }).sum();
    days += (0..i64::from(tm[4])).map(|m| month_days(m, year)).sum::<i64>() + i64::from(tm[3]) - 1;
    days * DAY + i64::from(tm[2]) * 3600 + i64::from(tm[1]) * 60 + i64::from(tm[0])
}

/// struct rtc_time for Unix seconds, date and time only.
fn tm(stamp: i64) -> Tm {
    let (mut days, of_day) = (stamp / DAY, stamp % DAY);
    let mut year = 1970;
    while days >= if leap(year) { 366 } else { 365 } {
        days -= if leap(year) { 366 } else { 365 };
        year += 1;
    }
    let mut month = 0;
    while days >= month_days(month, year) {
        days -= month_days(month, year);
        month += 1;
    }
    let f = |v: i64| v as i32;
    [f(of_day % 60), f(of_day / 60 % 60), f(of_day / 3600), f(days + 1), f(month), f(year - 1900), 0, 0, 0]
}

fn rtc_now(fd: i64) -> Result<i64, String> {
    let mut time = Tm::default();
    let ret = ioctl(fd, RTC_RD_TIME, &mut time);
    want(ret == 0, format!("RTC_RD_TIME returned {ret}"))?;
    Ok(seconds(&time))
}

fn rtc_set(fd: i64, stamp: i64) -> i64 {
    let mut time = tm(stamp);
    ioctl(fd, RTC_SET_TIME, &mut time)
}

/// Root sets the RTC and reads the new time back; bad dates are EINVAL and a
/// user is refused. The clock goes back to its own time, within the case's
/// few seconds.
pub(super) fn rtc_set_time() -> CaseResult {
    as_account(None, || {
        let fd = open("/dev/rtc0", O_RDONLY | O_CLOEXEC, 0);
        want(fd >= 0, format!("open /dev/rtc0 returned {fd}"))?;
        let result = (|| -> Checked {
            let start = rtc_now(fd)?;
            let set = rtc_set(fd, start + 60);
            ok("RTC_SET_TIME one minute ahead", set)?;
            // Put the clock back before anything can end the case.
            let moved = rtc_now(fd);
            let back = rtc_set(fd, moved.clone().map_or(start + 1, |at| at - 60));
            let moved = moved?;
            ok("RTC_SET_TIME back", back)?;
            let end = rtc_now(fd)?;
            want((60..=62).contains(&(moved - start)), format!("the RTC moved {} s for a 60 s step", moved - start))?;
            want((0..=4).contains(&(end - start)), format!("the RTC ends {} s from its start", end - start))?;
            let mut bad = tm(start);
            bad[4] = 12;
            refused("RTC_SET_TIME month 12", ioctl(fd, RTC_SET_TIME, &mut bad), EINVAL)?;
            let mut bad = tm(start);
            bad[3] = 31;
            bad[4] = 3; // 31 April
            refused("RTC_SET_TIME 31 April", ioctl(fd, RTC_SET_TIME, &mut bad), EINVAL)
        })();
        close(fd);
        result
    })?;
    as_account(Some(A), || {
        let fd = open("/dev/rtc0", O_RDONLY | O_CLOEXEC, 0);
        want(fd >= 0, format!("a user's open of /dev/rtc0 returned {fd}"))?;
        let now = rtc_now(fd);
        let set = rtc_set(fd, now.clone().unwrap_or(0));
        close(fd);
        now?;
        refused("a user's RTC_SET_TIME", set, EPERM)
    })
}

/// stat(2)'s raw return: 0, or the negated errno.
fn stat_ret(path: &str) -> i64 {
    let c = cpath(path);
    let mut st = libbreenix::fs::Stat::default();
    sc(nr::NEWFSTATAT, &[AT_FDCWD, c.as_ptr() as u64, &mut st as *mut _ as u64, 0])
}

fn wake_read(fd: i64) -> Result<WkAlrm, String> {
    let mut wake = WkAlrm { enabled: 9, pending: 9, ..WkAlrm::default() };
    let ret = ioctl(fd, RTC_WKALM_RD, &mut wake);
    want(ret == 0, format!("RTC_WKALM_RD returned {ret}"))?;
    Ok(wake)
}

fn wake_set(fd: i64, enabled: bool, at: i64) -> i64 {
    let mut wake = WkAlrm { enabled: u8::from(enabled), time: tm(at), ..WkAlrm::default() };
    ioctl(fd, RTC_WKALM_SET, &mut wake)
}

/// The checks on a clock with an alarm. `now` is the RTC's time.
fn alarm_checks(fd: i64, now: i64) -> Checked {
    // An alarm an hour behind the clock's time of day: next due in 23 hours.
    let earlier = tm(now - 3600);
    let mut alarm = earlier;
    ok("RTC_ALM_SET", ioctl(fd, RTC_ALM_SET, &mut alarm))?;
    let mut read_back = Tm::default();
    ok("RTC_ALM_READ", ioctl(fd, RTC_ALM_READ, &mut read_back))?;
    want(read_back[..3] == earlier[..3], format!("RTC_ALM_READ {read_back:?} for {earlier:?}"))?;
    let wake = wake_read(fd)?;
    let due = seconds(&wake.time) - now;
    want((DAY - 3600 - 5..=DAY - 3600).contains(&due), format!("the alarm is due in {due} s, not about 23 h"))?;
    want(wake.enabled == 0, "RTC_ALM_SET leaves the alarm off")?;
    ok("RTC_AIE_ON", sc(IOCTL, &[fd as u64, RTC_AIE_ON, 0]))?;
    let on = wake_read(fd)?;
    ok("RTC_AIE_OFF", sc(IOCTL, &[fd as u64, RTC_AIE_OFF, 0]))?;
    let off = wake_read(fd)?;
    want((on.enabled, on.pending, off.enabled) == (1, 0, 0), format!("AIE on {}/{}, off {}", on.enabled, on.pending, off.enabled))?;

    // rtcwake's two minutes ahead, then disabled at the same time.
    let ahead = now + 120;
    let set = wake_set(fd, true, ahead);
    let armed = wake_read(fd);
    let cleared = wake_set(fd, false, ahead);
    let after = wake_read(fd)?;
    ok("RTC_WKALM_SET enabled", set)?;
    ok("RTC_WKALM_SET disabled", cleared)?;
    let armed = armed?;
    want(armed.enabled == 1 && armed.pending == 0, format!("armed {}/{}", armed.enabled, armed.pending))?;
    want(seconds(&armed.time) == ahead, format!("RTC_WKALM_RD {:?} for {:?}", armed.time, tm(ahead)))?;
    want(after.enabled == 0 && seconds(&after.time) == ahead, "disabled at the same time")?;

    refused("an enabled alarm in the past", wake_set(fd, true, now - 10), EINVAL)?;
    let mut bad = WkAlrm { time: tm(ahead), ..WkAlrm::default() };
    bad.time[4] = 12;
    refused("RTC_WKALM_SET month 12", ioctl(fd, RTC_WKALM_SET, &mut bad), EINVAL)?;
    let mut bad = tm(now);
    bad[2] = 24;
    refused("RTC_ALM_SET hour 24", ioctl(fd, RTC_ALM_SET, &mut bad), EINVAL)?;
    // The PC RTC keeps a time of day only; QEMU's PL031 counts seconds.
    let later = wake_set(fd, true, now + 2 * DAY);
    if cfg!(target_arch = "x86_64") {
        refused("an enabled alarm two days ahead on the PC RTC", later, EINVAL)
    } else {
        let cleared = wake_set(fd, false, now + 2 * DAY);
        ok("an enabled alarm two days ahead on the PL031", later)?;
        ok("and disabled", cleared)
    }
}

/// The alarm: set, read, enabled, and disabled, by root only; the suspend
/// modes have no /sys/power/state.
pub(super) fn rtc_alarm() -> CaseResult {
    as_account(None, || {
        refused("stat /sys/power/state", stat_ret("/sys/power/state"), ENOENT)?;
        let fd = open("/dev/rtc0", O_RDONLY | O_CLOEXEC, 0);
        want(fd >= 0, format!("open /dev/rtc0 returned {fd}"))?;
        let mut saved = WkAlrm::default();
        let first = ioctl(fd, RTC_WKALM_RD, &mut saved);
        if first == -EINVAL && cfg!(target_arch = "aarch64") {
            // A firmware clock whose alarm Breenix does not drive yet: the
            // alarm requests are EINVAL.
            let result = refused("RTC_AIE_ON", sc(IOCTL, &[fd as u64, RTC_AIE_ON, 0]), EINVAL)
                .and_then(|()| refused("RTC_WKALM_SET", wake_set(fd, false, 0), EINVAL));
            close(fd);
            return result;
        }
        let mut clock = Tm::default();
        let saved_clock = ioctl(fd, RTC_ALM_READ, &mut clock);
        let result = (|| -> Checked {
            ok("RTC_WKALM_RD", first)?;
            ok("RTC_ALM_READ", saved_clock)?;
            alarm_checks(fd, rtc_now(fd)?)
        })();
        // Put back the alarm's time of day, then its enable.
        let put = if saved_clock == 0 { ioctl(fd, RTC_ALM_SET, &mut clock) } else { 0 };
        let enable = if saved.enabled != 0 { RTC_AIE_ON } else { RTC_AIE_OFF };
        let put_enable = sc(IOCTL, &[fd as u64, enable, 0]);
        close(fd);
        result?;
        ok("restoring the alarm time", put)?;
        ok("restoring the alarm enable", put_enable)
    })?;
    as_account(Some(A), || {
        let fd = open("/dev/rtc0", O_RDONLY | O_CLOEXEC, 0);
        want(fd >= 0, format!("a user's open of /dev/rtc0 returned {fd}"))?;
        let mut wake = WkAlrm::default();
        let read = ioctl(fd, RTC_WKALM_RD, &mut wake);
        let mut clock = Tm::default();
        let read_clock = ioctl(fd, RTC_ALM_READ, &mut clock);
        let set = ioctl(fd, RTC_WKALM_SET, &mut wake);
        let set_clock = ioctl(fd, RTC_ALM_SET, &mut clock);
        let on = sc(IOCTL, &[fd as u64, RTC_AIE_ON, 0]);
        let off = sc(IOCTL, &[fd as u64, RTC_AIE_OFF, 0]);
        close(fd);
        if read == -EINVAL && cfg!(target_arch = "aarch64") {
            // No alarm to refuse the user: the alarm requests are EINVAL.
            return refused("a user's RTC_WKALM_SET", set, EINVAL);
        }
        ok("a user's RTC_WKALM_RD", read)?;
        ok("a user's RTC_ALM_READ", read_clock)?;
        refused("a user's RTC_WKALM_SET", set, EPERM)?;
        refused("a user's RTC_ALM_SET", set_clock, EPERM)?;
        refused("a user's RTC_AIE_ON", on, EPERM)?;
        refused("a user's RTC_AIE_OFF", off, EPERM)
    })
}
