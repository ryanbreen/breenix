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
//! Safety on a real machine. Each case reads the state it will change in the
//! case process, runs its checks in a child, and then, whatever the child did,
//! puts that state back from the case process and checks it: the watchdog
//! stopped with its timeout, the RTC within 2 s of its own time, and the alarm
//! off at its saved time. The watchdog child writes the magic V before
//! its other requests. The alarm case changes only an alarm that is off and
//! has no date qualifier, enables one only for an instant and for a time ahead, and
//! does not ask for suspend.
use super::{as_account, close, cpath, open, refused, sc, want, write_fd, Checked, A, AT_FDCWD, EPERM, O_CLOEXEC, O_WRONLY};
use super::nr;
use breenix_suite::suite::{fail, CaseError, CaseResult};
use libbreenix::syscall::nr::IOCTL;
use std::time::Instant;

const ENOENT: i64 = 2;
const EIO: i64 = 5;
const EINVAL: i64 = 22;
const O_RDONLY: u64 = 0;

/// Watchdog API requests: _IOR('W', n, int), and GETSUPPORT's struct
/// watchdog_info (40 bytes).
const WDIOC_GETSUPPORT: u64 = 0x8028_5700;
const WDIOC_GETSTATUS: u64 = 0x8004_5701;
const WDIOC_GETBOOTSTATUS: u64 = 0x8004_5702;
const WDIOC_KEEPALIVE: u64 = 0x8004_5705;
const WDIOC_SETTIMEOUT: u64 = 0xc004_5706;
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

/// A request without an argument.
fn ioctl_none(fd: i64, request: u64) -> i64 {
    sc(IOCTL, &[fd as u64, request, 0])
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
}

fn ok(what: &str, ret: i64) -> Checked {
    want(ret == 0, format!("{what} returned {ret}"))
}

fn message(error: CaseError) -> String {
    match error {
        CaseError::Fail(msg) | CaseError::Skip(msg) => msg,
    }
}

/// The child's checks and the case process's cleanup, both reported.
fn report(checks: CaseResult, cleanup: Checked) -> CaseResult {
    match (checks, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(c)) => fail(format!("cleanup: {c}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(c)) => fail(format!("{}; cleanup: {c}", message(e))),
    }
}

/// Write the magic character, retrying a failed write; 1 on success.
fn magic(fd: i64) -> i64 {
    (0..20).map(|_| write_fd(fd, b"V")).find(|&ret| ret == 1).unwrap_or(-1)
}

fn watchdog_timeout() -> Result<i32, String> {
    read(&format!("{DOG}/timeout"))?.trim().parse().map_err(|_| String::from("sysfs timeout is not a number"))
}

/// The watchdog's state through sysfs, with the values its requests give.
pub(super) fn watchdog_status() -> CaseResult {
    let state = read(&format!("{DOG}/state"))?;
    if state != "inactive\n" {
        return fail(format!("the watchdog is {state:?} before the case; it is someone else's"));
    }
    let timeout = watchdog_timeout()?;
    let checks = as_account(None, || {
        let fd = open("/dev/watchdog", O_WRONLY | O_CLOEXEC, 0);
        if fd < 0 {
            return Err(format!("open /dev/watchdog returned {fd}"));
        }
        // The magic character first: from here a close stops the timer.
        let wrote = magic(fd);
        let result = if wrote == 1 { watchdog_requests(fd) } else { Err(String::from("writing V failed")) };
        let mut back = timeout;
        let restored = ioctl_int(fd, WDIOC_SETTIMEOUT, &mut back);
        close(fd);
        result?;
        ok("SETTIMEOUT back", restored)?;
        want(back == timeout, format!("SETTIMEOUT back gave {back} of {timeout}"))?;
        want(read(&format!("{DOG}/state"))? == "inactive\n", "magic close stops it")?;
        want(read(&format!("{DOG}/timeleft"))? == "0\n", "time left reads 0 after magic close")
    });
    report(checks, watchdog_cleanup(timeout))
}

/// In the case process: the watchdog stopped, at its old timeout. Putting it
/// back here means the child left it otherwise, which fails the case.
fn watchdog_cleanup(timeout: i32) -> Checked {
    let state = read(&format!("{DOG}/state"))?;
    let now = watchdog_timeout()?;
    if state == "inactive\n" && now == timeout {
        return Ok(());
    }
    let fd = open("/dev/watchdog", O_WRONLY | O_CLOEXEC, 0);
    if fd < 0 {
        return Err(format!("the watchdog was left {state:?} at {now} s, and reopening it returned {fd}"));
    }
    let mut back = timeout;
    let set = ioctl_int(fd, WDIOC_SETTIMEOUT, &mut back);
    let wrote = magic(fd);
    close(fd);
    let after = read(&format!("{DOG}/state"))?;
    Err(format!(
        "the watchdog was left {state:?} at {now} s; put back: SETTIMEOUT {set}, V {wrote}, now {after:?} at {} s",
        watchdog_timeout()?
    ))
}

fn watchdog_requests(fd: i64) -> Checked {
    let mut info = WatchdogInfo { options: 0, firmware_version: 1, identity: [0xff; 32] };
    ok("GETSUPPORT", ioctl(fd, WDIOC_GETSUPPORT, &mut info))?;
    let common = WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE | WDIOF_KEEPALIVEPING;
    want(info.options & common == common, format!("options {:#x} lack {common:#x}", info.options))?;
    let end = info.identity.iter().position(|&b| b == 0).unwrap_or(32);
    let name = String::from_utf8_lossy(&info.identity[..end]).into_owned();
    // Read after the open: on x86 the open is when the kernel picks the backend.
    let identity = read(&format!("{DOG}/identity"))?;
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

    let mut seconds = 60;
    ok("SETTIMEOUT 60", ioctl_int(fd, WDIOC_SETTIMEOUT, &mut seconds))?;
    want(seconds == 60, format!("SETTIMEOUT gave {seconds}"))?;
    let mut left = -1;
    ok("GETTIMELEFT", ioctl_int(fd, WDIOC_GETTIMELEFT, &mut left))?;
    let sysfs_left: i32 = read(&format!("{DOG}/timeleft"))?.trim().parse().map_err(|_| "timeleft")?;
    want((57..=60).contains(&left), format!("GETTIMELEFT {left} of 60"))?;
    want((56..=left).contains(&sysfs_left), format!("sysfs timeleft {sysfs_left}, GETTIMELEFT {left}"))?;
    let timeout = read(&format!("{DOG}/timeout"))?;
    let state = read(&format!("{DOG}/state"))?;
    want(timeout == "60\n" && state == "active\n", format!("sysfs timeout {timeout:?}, state {state:?}"))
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

fn open_rtc() -> Result<i64, String> {
    let fd = open("/dev/rtc0", O_RDONLY | O_CLOEXEC, 0);
    if fd < 0 { Err(format!("open /dev/rtc0 returned {fd}")) } else { Ok(fd) }
}

/// The RTC's own time now, from `start` read at `then`: whole seconds, rounded.
fn expected(start: i64, then: Instant) -> i64 {
    start + ((then.elapsed().as_millis() + 500) / 1000) as i64
}

/// On ARM64, a firmware clock Breenix does not drive yet answers the alarm
/// requests with EINVAL and RTC_SET_TIME with EIO (the VM catch-up).
fn firmware_clock(fd: i64) -> bool {
    let mut wake = WkAlrm::default();
    cfg!(target_arch = "aarch64") && ioctl(fd, RTC_WKALM_RD, &mut wake) == -EINVAL
}

/// Root sets the RTC and reads the new time back; bad dates are EINVAL and a
/// user is refused. The case process puts the clock back if the child did not.
pub(super) fn rtc_set_time() -> CaseResult {
    let fd = open_rtc()?;
    let start = rtc_now(fd);
    let then = Instant::now();
    let start = match start {
        Ok(start) => start,
        Err(e) => { close(fd); return fail(e); }
    };
    if firmware_clock(fd) {
        let result = refused("RTC_SET_TIME on a firmware clock", rtc_set(fd, start), EIO);
        close(fd);
        return Ok(result?);
    }
    let checks = as_account(None, || {
        let fd = open_rtc()?;
        let ahead = expected(start, then) + 60;
        let set = rtc_set(fd, ahead);
        if set != 0 {
            close(fd);
            return Err(format!("RTC_SET_TIME one minute ahead returned {set}"));
        }
        let moved = rtc_now(fd);
        let back = rtc_set(fd, expected(start, then));
        let end = rtc_now(fd);
        let result = (|| -> Checked {
            let moved = moved?;
            want((ahead - 1..=ahead + 1).contains(&moved), format!("the RTC read {} s from the time set", moved - ahead))?;
            ok("RTC_SET_TIME back", back)?;
            let off = end? - expected(start, then);
            want((-2..=2).contains(&off), format!("the RTC ends {off} s from its own time"))?;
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
    });
    let cleanup = (|| -> Checked {
        let now = rtc_now(fd)?;
        let want_at = expected(start, then);
        if (now - want_at).abs() <= 2 {
            return Ok(());
        }
        let put = rtc_set(fd, want_at);
        Err(format!("the RTC was left {} s off its own time; putting it back returned {put}", now - want_at))
    })();
    close(fd);
    report(checks, cleanup)?;
    as_account(Some(A), || {
        let fd = open_rtc()?;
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

/// The checks, in the child. `now` is the RTC's time.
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
    ok("RTC_AIE_ON", ioctl_none(fd, RTC_AIE_ON))?;
    let on = wake_read(fd);
    ok("RTC_AIE_OFF", ioctl_none(fd, RTC_AIE_OFF))?;
    let (on, off) = (on?, wake_read(fd)?);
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
    // The PC RTC keeps a time of day only, so a day ahead is out of reach;
    // QEMU's PL031 counts seconds.
    if cfg!(target_arch = "x86_64") {
        refused("an enabled alarm a day ahead on the PC RTC", wake_set(fd, true, now + DAY), EINVAL)?;
        refused("an enabled alarm two days ahead on the PC RTC", wake_set(fd, true, now + 2 * DAY), EINVAL)
    } else {
        let later = wake_set(fd, true, now + 2 * DAY);
        let cleared = wake_set(fd, false, now + 2 * DAY);
        ok("an enabled alarm two days ahead on the PL031", later)?;
        ok("and disabled", cleared)
    }
}

/// In the case process: the alarm off, at its saved time, whatever the child
/// did. The interrupt enable goes first; it does not read the clock.
fn alarm_cleanup(fd: i64, saved: &WkAlrm, clock: &Tm) -> Checked {
    let off = ioctl_none(fd, RTC_AIE_OFF);
    let put = if cfg!(target_arch = "aarch64") {
        let mut wake = WkAlrm { time: saved.time, ..WkAlrm::default() };
        ioctl(fd, RTC_WKALM_SET, &mut wake)
    } else {
        let mut clock = *clock;
        ioctl(fd, RTC_ALM_SET, &mut clock)
    };
    let now = wake_read(fd);
    ok("RTC_AIE_OFF", off)?;
    ok("restoring the alarm time", put)?;
    let now = now?;
    let fields = if cfg!(target_arch = "aarch64") { 6 } else { 3 };
    want(now.enabled == 0, "the alarm is left off")?;
    want(now.time[..fields] == saved.time[..fields], format!("the alarm is left at {:?}, not {:?}", now.time, saved.time))
}

/// The alarm: set, read, enabled, and disabled, by root only; the suspend
/// modes have no /sys/power/state.
pub(super) fn rtc_alarm() -> CaseResult {
    refused("stat /sys/power/state", stat_ret("/sys/power/state"), ENOENT)?;
    let fd = open_rtc()?;
    if firmware_clock(fd) {
        let result = refused("RTC_AIE_ON", ioctl_none(fd, RTC_AIE_ON), EINVAL)
            .and_then(|()| refused("RTC_WKALM_SET", wake_set(fd, false, 0), EINVAL));
        close(fd);
        return Ok(result?);
    }
    // Go on only when the alarm is off and can be put back exactly. Don't-care
    // bytes come back through RTC_ALM_SET; a day-of-month qualifier (the date
    // reads -1 while each time field is set) would not, so it stops the case.
    let mut saved = WkAlrm::default();
    let mut clock = Tm::default();
    let snapshot = (ioctl(fd, RTC_WKALM_RD, &mut saved), ioctl(fd, RTC_ALM_READ, &mut clock));
    let usable = (|| -> Checked {
        ok("RTC_WKALM_RD", snapshot.0)?;
        ok("RTC_ALM_READ", snapshot.1)?;
        want(saved.enabled == 0, "an alarm is enabled; the case does not change a live alarm")?;
        let qualified = clock[..3].iter().all(|&f| f >= 0) && saved.time[3] < 0;
        want(!qualified, format!(
            "the alarm {:?} has a day-of-month qualifier the case could not put back",
            saved.time
        ))
    })();
    if let Err(e) = usable {
        close(fd);
        return fail(e);
    }
    let checks = as_account(None, || {
        let fd = open_rtc()?;
        let result = rtc_now(fd).and_then(|now| alarm_checks(fd, now));
        close(fd);
        result
    });
    let cleanup = alarm_cleanup(fd, &saved, &clock);
    close(fd);
    report(checks, cleanup)?;
    as_account(Some(A), || {
        let fd = open_rtc()?;
        let mut wake = WkAlrm::default();
        let read = ioctl(fd, RTC_WKALM_RD, &mut wake);
        let mut clock = Tm::default();
        let read_clock = ioctl(fd, RTC_ALM_READ, &mut clock);
        let set = ioctl(fd, RTC_WKALM_SET, &mut wake);
        let set_clock = ioctl(fd, RTC_ALM_SET, &mut clock);
        let on = ioctl_none(fd, RTC_AIE_ON);
        let off = ioctl_none(fd, RTC_AIE_OFF);
        close(fd);
        ok("a user's RTC_WKALM_RD", read)?;
        ok("a user's RTC_ALM_READ", read_clock)?;
        refused("a user's RTC_WKALM_SET", set, EPERM)?;
        refused("a user's RTC_ALM_SET", set_clock, EPERM)?;
        refused("a user's RTC_AIE_ON", on, EPERM)?;
        refused("a user's RTC_AIE_OFF", off, EPERM)
    })
}
