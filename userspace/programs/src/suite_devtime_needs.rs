//! Device and time cases for the users suite (kernel wave 2 lane 4): the
//! watchdog's status requests and sysfs files (K63), root setting the RTC
//! (K79), and the RTC alarm and its sysfs folder, with rtcwake (K62).
//!
//! Sources: watchdog(4) and the kernel's watchdog API and
//! sysfs-class-watchdog documents; rtc(4), rtcwake(8), and the
//! sysfs-class-rtc and sysfs-devices-power documents; open(2) for O_PATH;
//! ioctl(2) for the request encoding. The request numbers and WDIOF_* flags are interface facts from
//! the published ABI headers linux/watchdog.h and linux/rtc.h, which the
//! rust-lang libc crate does not bind.
//!
//! Safety on a real machine. Each case reads the state it will change in the
//! case process, runs its checks in a child, and then, when the child has
//! ended, puts that state back from the case process and checks it: the
//! watchdog stopped with its timeout, the RTC within 2 s of its own time, and
//! the alarm off at its saved time. The case process holds the open watchdog
//! itself and writes the magic V before the child runs. The
//! clock is stepped only with no alarm enabled. The alarm case changes only an
//! alarm that is off and that it can put back exactly, enables one only for an
//! instant and for a time ahead, and does not ask for suspend. A case the
//! suite runner kills at its time limit (10 s) gets no cleanup, so each case
//! makes its changes in a run of requests that do not block.
use super::{as_account, close, cpath, open, refused, sc, try_open, want, write_fd, Checked, A, AT_FDCWD, EACCES, EPERM, O_CLOEXEC, O_WRONLY};
use super::nr;
use super::suite_proc_needs::poll_in;
use breenix_suite::suite::{fail, value, CaseError, CaseResult};
use libbreenix::syscall::nr::{IOCTL, READ};
use std::time::{Duration, Instant};

const ENOENT: i64 = 2;
const EIO: i64 = 5;
const ENOTDIR: i64 = 20;
const EINVAL: i64 = 22;
const EROFS: i64 = 30;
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
const RTC_UIE_ON: u64 = 0x7003;
const RTC_UIE_OFF: u64 = 0x7004;
const RTC_ALM_SET: u64 = 0x4024_7007;
const RTC_ALM_READ: u64 = 0x8024_7008;
const RTC_WKALM_SET: u64 = 0x4028_700f;
const RTC_WKALM_RD: u64 = 0x8028_7010;

const DOG: &str = "/sys/class/watchdog/watchdog0";
const CLOCK: &str = "/sys/class/rtc/rtc0";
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

pub(super) fn message(error: CaseError) -> String {
    match error {
        CaseError::Fail(msg) | CaseError::Skip(msg) => msg,
    }
}

/// The child's checks and the case process's cleanup, both reported.
fn report(checks: CaseResult, cleanup: Checked) -> CaseResult {
    match (checks, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(c)) => fail(format!("after the child: {c}")),
        (Err(e), Ok(())) => Err(e),
        (Err(e), Err(c)) => fail(format!("{}; after the child: {c}", message(e))),
    }
}

/// Write the magic character until a write lands, feeding the timer between
/// attempts so each retry starts with the whole timeout left; 1 on success.
/// The magic stays set through later requests until a write without a V.
fn magic(fd: i64) -> i64 {
    for _ in 0..1000 {
        if write_fd(fd, b"V") == 1 {
            return 1;
        }
        let mut unused = 0;
        ioctl_int(fd, WDIOC_KEEPALIVE, &mut unused);
    }
    -1
}

fn watchdog_timeout() -> Result<i32, String> {
    read(&format!("{DOG}/timeout"))?.trim().parse().map_err(|_| String::from("sysfs timeout is not a number"))
}

/// The watchdog's state through sysfs, with the values its requests give.
/// The case process owns the open watchdog: it opens it, writes the magic V,
/// lets a child run the checks on the inherited descriptor (the device is
/// released when the last holder closes it, so the child's exit does not stop
/// it), and then puts the timeout back, writes V again, and closes it itself,
/// whatever the child did.
pub(super) fn watchdog_status() -> CaseResult {
    let state = read(&format!("{DOG}/state"))?;
    if state != "inactive\n" {
        return fail(format!("the watchdog is {state:?} before the case; it is someone else's"));
    }
    let timeout = watchdog_timeout()?;
    let fd = open("/dev/watchdog", O_WRONLY | O_CLOEXEC, 0);
    if fd < 0 {
        return fail(format!("open /dev/watchdog returned {fd}"));
    }
    // The magic character first: from here a close stops the timer.
    let wrote = magic(fd);
    let checks = if wrote == 1 { as_account(None, || watchdog_requests(fd)) } else { fail("writing V failed") };
    let mut back = timeout;
    let restored = ioctl_int(fd, WDIOC_SETTIMEOUT, &mut back);
    let last = magic(fd);
    close(fd);
    let after = (|| -> Checked {
        want(last == 1, "writing V before the close failed")?;
        ok("SETTIMEOUT back", restored)?;
        want(back == timeout, format!("SETTIMEOUT back gave {back} of {timeout}"))?;
        want(read(&format!("{DOG}/state"))? == "inactive\n", "magic close stops it")?;
        want(read(&format!("{DOG}/timeleft"))? == "0\n", "time left reads 0 after magic close")?;
        want(watchdog_timeout()? == timeout, "the timeout is back")
    })();
    report(checks, after)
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
    let user = || as_account(Some(A), || {
        let fd = open_rtc()?;
        let now = rtc_now(fd);
        let set = rtc_set(fd, now.clone().unwrap_or(0));
        close(fd);
        now?;
        refused("a user's RTC_SET_TIME", set, EPERM)
    });
    // A firmware clock checks the date before refusing the write, so the time
    // offered must be one RTC_SET_TIME takes (2000-2099).
    if firmware_clock(fd) {
        let result = want((100..=199).contains(&tm(start)[5]), format!(
            "the clock reads {:?}; a firmware clock is checked only inside 2000-2099", tm(start)
        ))
            .and_then(|()| refused("RTC_SET_TIME on a firmware clock", rtc_set(fd, start), EIO))
            .and_then(|()| bad_dates(fd, start));
        close(fd);
        result?;
        return user();
    }
    // Step the clock only where both the step and the way back are years
    // RTC_SET_TIME takes (2000-2099), and only with no alarm enabled that the
    // minute ahead could match.
    let preflight = (|| -> Checked {
        let (from, to) = (tm(start)[5], tm(start + 120)[5]);
        want((100..=199).contains(&from) && (100..=199).contains(&to), format!(
            "the RTC reads {:?}; the case steps the clock only inside 2000-2099", tm(start)
        ))?;
        let mut wake = WkAlrm::default();
        ok("RTC_WKALM_RD", ioctl(fd, RTC_WKALM_RD, &mut wake))?;
        want(wake.enabled == 0, "an RTC alarm is enabled; the case does not step the clock toward it")
    })();
    if let Err(e) = preflight {
        close(fd);
        return fail(e);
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
            bad_dates(fd, start)
        })();
        close(fd);
        result
    });
    let cleanup = clock_back(fd, start, then);
    close(fd);
    report(checks, cleanup)?;
    user()
}

/// Wait for the clock's next second: how many began since the last read, and when.
fn next_second(fd: i64) -> Result<(u64, Instant), String> {
    let mut data = [0u64];
    let got = sc(READ, &[fd as u64, data.as_mut_ptr() as u64, 8]);
    let at = Instant::now();
    // RTC_IRQF | RTC_UF in the low byte, and the count above it.
    want(got == 8 && data[0] & 0xff == 0x90, format!("a read of /dev/rtc0 returned {got} with {:#x}", data[0]))?;
    Ok((data[0] >> 8, at))
}

/// The update interrupt, and what a write does to the clock's second. A PC's clock is
/// set 700 ms into a second, which delays the next one by 200 ms, and then 300 ms into
/// that one, which takes the delay back, so its seconds end up where they were.
pub(super) fn rtc_seconds() -> CaseResult {
    let fd = open_rtc()?;
    let result = (|| -> Checked {
        let mut word = [0u64];
        let mut read = |fd: i64| sc(READ, &[fd as u64, word.as_mut_ptr() as u64, 8]);
        refused("a read before RTC_UIE_ON", read(fd), EINVAL)?;
        if firmware_clock(fd) {
            return refused("RTC_UIE_ON on a firmware clock", ioctl_none(fd, RTC_UIE_ON), EINVAL);
        }
        ok("RTC_UIE_ON", ioctl_none(fd, RTC_UIE_ON))?;
        next_second(fd)?;
        want(poll_in(fd, 100)? == 0, "the clock is readable just after its second was read")?;
        want(poll_in(fd, 2000)? == 1, "the clock is not readable within two seconds")?;
        let (count, _) = next_second(fd)?;
        want(count == 1, format!("one second counts as {count}"))?;
        let (_, first) = next_second(fd)?;
        let second = rtc_now(fd)?;
        let (_, next) = next_second(fd)?;
        let took = (next - first).as_millis();
        want((900..=1100).contains(&took), format!("a second of the clock took {took} ms"))?;
        want(rtc_now(fd)? == second + 1, "the clock's time did not move by the second")?;
        if cfg!(target_arch = "x86_64") {
            std::thread::sleep(Duration::from_millis(700).saturating_sub(next.elapsed()));
            ok("RTC_SET_TIME", rtc_set(fd, second + 1))?;
            let (_, late) = next_second(fd)?;
            let took = (late - next).as_millis();
            std::thread::sleep(Duration::from_millis(300).saturating_sub(late.elapsed()));
            ok("RTC_SET_TIME", rtc_set(fd, second + 2))?;
            let (_, again) = next_second(fd)?;
            let whole = (again - next).as_millis();
            value("late", took as i64, "ms", Some((1150, 1250)));
            want((1150..=1250).contains(&took), format!("set 700 ms into a second, the next came at {took} ms"))?;
            want((1950..=2050).contains(&whole), format!("the clock's seconds ended {whole} ms from the start, not 2000"))?;
        }
        ok("RTC_UIE_OFF", ioctl_none(fd, RTC_UIE_OFF))?;
        refused("a read after RTC_UIE_OFF", read(fd), EINVAL)
    })();
    close(fd);
    result.map_err(CaseError::Fail)
}

/// Dates that do not exist are refused with EINVAL.
fn bad_dates(fd: i64, start: i64) -> Checked {
    let mut bad = tm(start);
    bad[4] = 12;
    refused("RTC_SET_TIME month 12", ioctl(fd, RTC_SET_TIME, &mut bad), EINVAL)?;
    let mut bad = tm(start);
    bad[3] = 31;
    bad[4] = 3; // 31 April
    refused("RTC_SET_TIME 31 April", ioctl(fd, RTC_SET_TIME, &mut bad), EINVAL)
}

/// In the case process: the RTC within 2 s of its own time (`start` read at
/// `then`, plus the time since). A clock that is off, or that cannot be read,
/// is set to that time and read back, up to three times; either way the case
/// fails, since the child should have put it back.
fn clock_back(fd: i64, start: i64, then: Instant) -> Checked {
    let off = |read: Result<i64, String>| read.map(|now| now - expected(start, then));
    let found = off(rtc_now(fd));
    if matches!(found, Ok(off) if off.abs() <= 2) {
        return Ok(());
    }
    let mut tries = Vec::new();
    for _ in 0..3 {
        let put = rtc_set(fd, expected(start, then));
        let after = off(rtc_now(fd));
        if put == 0 && matches!(after, Ok(off) if off.abs() <= 2) {
            return Err(format!("the RTC was left off its own time ({found:?} s); it is back"));
        }
        tries.push(format!("set {put}, then off {after:?} s"));
    }
    Err(format!("the RTC was left off its own time ({found:?} s) and could not be put back: {}", tries.join("; ")))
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
    // QEMU's PL031 counts seconds. The clock is read again just before, and
    // the alarm asked for 2 s past a day, so a tick in between still leaves it
    // out of reach; the exact one-day bound is the host tests'.
    if cfg!(target_arch = "x86_64") {
        let now = rtc_now(fd)?;
        refused("an enabled alarm just over a day ahead on the PC RTC", wake_set(fd, true, now + DAY + 2), EINVAL)?;
        refused("an enabled alarm two days ahead on the PC RTC", wake_set(fd, true, now + 2 * DAY), EINVAL)
    } else {
        let later = wake_set(fd, true, now + 2 * DAY);
        let cleared = wake_set(fd, false, now + 2 * DAY);
        ok("an enabled alarm two days ahead on the PL031", later)?;
        ok("and disabled", cleared)
    }
}

/// The alarm as a case finds it, for `alarm_cleanup`. An error unless it is
/// off and can be put back as it was. A date that reads -1 means a don't-care
/// byte or a day-of-month qualifier, and the requests cannot tell them apart;
/// a qualifier would not come back, so either stops the case. The PL031's
/// match must be a date RTC_WKALM_SET takes (up to 2105) for the same reason.
fn saved_alarm(fd: i64) -> Result<(WkAlrm, Tm), String> {
    let mut saved = WkAlrm::default();
    let mut clock = Tm::default();
    ok("RTC_WKALM_RD", ioctl(fd, RTC_WKALM_RD, &mut saved))?;
    ok("RTC_ALM_READ", ioctl(fd, RTC_ALM_READ, &mut clock))?;
    want(saved.enabled == 0, "an alarm is enabled; the case does not change a live alarm")?;
    want(saved.time[..6].iter().all(|&f| f >= 0) && saved.time[5] <= 205, format!(
        "the alarm reads {:?}; the case changes only an alarm it can put back exactly",
        saved.time
    ))?;
    Ok((saved, clock))
}

/// In the case process: the alarm off, at its saved time, whatever the child
/// did, tried up to three times. The interrupt enable goes first; it does not
/// read the clock. This checks the final state: the child's own test alarms
/// are replaced here, not left for it to put back.
fn alarm_cleanup(fd: i64, saved: &WkAlrm, clock: &Tm) -> Checked {
    let fields = if cfg!(target_arch = "aarch64") { 6 } else { 3 };
    let mut tries = Vec::new();
    for _ in 0..3 {
        let off = ioctl_none(fd, RTC_AIE_OFF);
        let put = if cfg!(target_arch = "aarch64") {
            let mut wake = WkAlrm { time: saved.time, ..WkAlrm::default() };
            ioctl(fd, RTC_WKALM_SET, &mut wake)
        } else {
            let mut clock = *clock;
            ioctl(fd, RTC_ALM_SET, &mut clock)
        };
        let now = wake_read(fd);
        let restored = matches!(&now, Ok(now) if now.enabled == 0 && now.time[..fields] == saved.time[..fields]);
        if off == 0 && put == 0 && restored {
            return Ok(());
        }
        tries.push(format!("AIE_OFF {off}, restore {put}, then {:?}", now.map(|now| (now.enabled, now.time))));
    }
    Err(format!("the alarm could not be put back to off at {:?}: {}", saved.time, tries.join("; ")))
}

/// The alarm: set, read, enabled, and disabled, by root only; the suspend
/// modes have no /sys/power/state.
pub(super) fn rtc_alarm() -> CaseResult {
    refused("stat /sys/power/state", stat_ret("/sys/power/state"), ENOENT)?;
    let fd = open_rtc()?;
    // A firmware clock refuses each of the six alarm requests (EINVAL) before
    // looking at who asks. That it is one is confirmed apart from the alarm,
    // before any alarm request: its RTC_SET_TIME is EIO, where the driven
    // PL031 would take the time it already reads. RTC_SET_TIME takes only
    // 2000-2099, so a clock outside those years cannot be confirmed and fails.
    if firmware_clock(fd) {
        let confirmed = rtc_now(fd).and_then(|now| {
            want((100..=199).contains(&tm(now)[5]), format!(
                "the clock reads {:?}; a firmware clock is confirmed only inside 2000-2099", tm(now)
            ))?;
            refused("RTC_SET_TIME where the alarm requests are EINVAL", rtc_set(fd, now), EIO)
        });
        if let Err(e) = confirmed {
            close(fd);
            return fail(e);
        }
        let mut wake = WkAlrm::default();
        let mut clock = Tm::default();
        let answers = [
            ("RTC_WKALM_RD", ioctl(fd, RTC_WKALM_RD, &mut wake)),
            ("RTC_ALM_READ", ioctl(fd, RTC_ALM_READ, &mut clock)),
            ("RTC_WKALM_SET", wake_set(fd, false, 0)),
            ("RTC_ALM_SET", ioctl(fd, RTC_ALM_SET, &mut clock)),
            ("RTC_AIE_ON", ioctl_none(fd, RTC_AIE_ON)),
            ("RTC_AIE_OFF", ioctl_none(fd, RTC_AIE_OFF)),
        ];
        close(fd);
        for (what, ret) in answers {
            refused(&format!("{what} on a firmware clock"), ret, EINVAL)?;
        }
        return Ok(());
    }
    let (saved, clock) = match saved_alarm(fd) {
        Ok(saved) => saved,
        Err(e) => { close(fd); return fail(e); }
    };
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

fn clock_file(name: &str) -> Result<String, String> {
    read(&format!("{CLOCK}/{name}"))
}

/// The class folder against the device: its number, and a time between two
/// RTC_RD_TIME reads. Its files are read-only, and with no sleep state to
/// wake from there is no device/power/wakeup.
fn class_folder(fd: i64) -> Checked {
    use std::os::unix::fs::MetadataExt;
    let rdev = std::fs::metadata("/dev/rtc0").map_err(|e| format!("stat /dev/rtc0: {e}"))?.rdev();
    // major(3) and minor(3) of numbers below 256.
    let number = format!("{}:{}\n", rdev >> 8 & 0xff, rdev & 0xff);
    let dev = clock_file("dev")?;
    want(dev == number, format!("dev {dev:?}, stat {number:?}"))?;
    want(clock_file("name")?.trim().len() > 1, "the clock has a name")?;
    let hctosys = clock_file("hctosys")?;
    want(hctosys == "1\n", format!("hctosys {hctosys:?}; the system clock starts from the RTC"))?;
    let before = rtc_now(fd)?;
    let (epoch, date, time) = (clock_file("since_epoch")?, clock_file("date")?, clock_file("time")?);
    let after = rtc_now(fd)?;
    let epoch: i64 = epoch.trim().parse().map_err(|_| format!("since_epoch {epoch:?}"))?;
    want((before..=after).contains(&epoch), format!("since_epoch {epoch}, not {before} to {after}"))?;
    let shown = |at: i64| {
        let [second, minute, hour, day, month, year, ..] = tm(at);
        (format!("{:04}-{:02}-{day:02}\n", year + 1900, month + 1), format!("{hour:02}:{minute:02}:{second:02}\n"))
    };
    want((before..=after).any(|at| shown(at).0 == date), format!("date {date:?} at {before}"))?;
    want((before..=after).any(|at| shown(at).1 == time), format!("time {time:?} at {before}"))?;
    refused("open since_epoch for writing", try_open(&format!("{CLOCK}/since_epoch"), O_WRONLY), EROFS)?;
    refused("stat the wakeup file", stat_ret(&format!("{CLOCK}/device/power/wakeup")), ENOENT)
}

/// open(2), O_PATH: a handle opened through a handle is still the device to
/// fstat, and opens as it, however many opens deep.
fn held_twice() -> Checked {
    use std::os::{fd::AsRawFd, unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt}};
    let pin = |path: &str| std::fs::OpenOptions::new().read(true).custom_flags(libbreenix::fs::O_PATH as i32)
        .open(path).map_err(|e| format!("open {path} with O_PATH: {e}"));
    let rdev = std::fs::metadata("/dev/rtc0").map_err(|e| format!("stat /dev/rtc0: {e}"))?.rdev();
    let mut held = pin("/dev/rtc0")?;
    for depth in 1..=2 {
        held = pin(&format!("/proc/self/fd/{}", held.as_raw_fd()))?;
        let stat = held.metadata().map_err(|e| format!("fstat handle {depth}: {e}"))?;
        want(stat.file_type().is_char_device() && stat.rdev() == rdev, format!(
            "handle {depth} is mode {:o}, device {:#x}, not the clock's {rdev:#x}", stat.mode(), stat.rdev()
        ))?;
    }
    let fd = open(&format!("/proc/self/fd/{}", held.as_raw_fd()), O_RDONLY | O_CLOEXEC, 0);
    want(fd >= 0, format!("open the clock held twice over returned {fd}"))?;
    let now = rtc_now(fd);
    close(fd);
    now.map(|_| ())
}

/// open(2): a device held with O_PATH opens through /proc/self/fd, with the
/// permission check of any open.
fn held_device() -> Checked {
    let through = |device: &str, flags: u64| -> Result<i64, String> {
        let held = open(device, libbreenix::fs::O_PATH as u64 | O_CLOEXEC, 0);
        want(held >= 0, format!("open {device} with O_PATH returned {held}"))?;
        let fd = open(&format!("/proc/self/fd/{held}"), flags | O_CLOEXEC, 0);
        close(held);
        Ok(fd)
    };
    let fd = through("/dev/rtc0", O_RDONLY)?;
    want(fd >= 0, format!("open the held clock returned {fd}"))?;
    let now = rtc_now(fd);
    close(fd);
    now?;
    held_twice()?;
    refused("open the held clock as a directory", through("/dev/rtc0", libbreenix::fs::O_DIRECTORY as u64)?, ENOTDIR)?;
    let as_user = as_account(Some(A), || {
        refused("a user's open of the held /dev/uinput, root's alone", through("/dev/uinput", O_RDONLY)?, EACCES)
    });
    as_user.map_err(message)
}

/// `rtcwake ARGS -u`: its exit status and what it wrote.
fn rtcwake(args: &[&str]) -> Result<(Option<i32>, String), String> {
    let output = std::process::Command::new("/usr/bin/rtcwake").args(args).arg("-u").output()
        .map_err(|e| format!("run rtcwake {args:?}: {e}"))?;
    let text = [output.stdout, output.stderr].concat();
    Ok((output.status.code(), String::from_utf8_lossy(&text).into_owned()))
}

/// rtcwake's show, set, and disable on a clock whose alarm is off.
fn rtcwake_checks(fd: i64) -> Checked {
    let off = || -> Checked {
        let show = rtcwake(&["-m", "show"])?;
        want(show == (Some(0), "alarm: off\n".into()), format!("show with no alarm: {show:?}"))?;
        let wakealarm = clock_file("wakealarm")?;
        want(wakealarm.is_empty(), format!("wakealarm {wakealarm:?} with no alarm"))
    };
    off()?;
    refused("root's open of wakealarm for writing", try_open(&format!("{CLOCK}/wakealarm"), O_WRONLY), EROFS)?;
    let before = rtc_now(fd)?;
    let set = rtcwake(&["-m", "no", "-s", "3600"])?;
    let after = rtc_now(fd)?;
    want(set.0 == Some(0) && set.1.starts_with("rtcwake: wakeup using /dev/rtc0 at "), format!("set: {set:?}"))?;
    let wake = wake_read(fd)?;
    let at = seconds(&wake.time);
    // rtcwake sets a relative alarm a second later than asked, from a clock
    // read between the two here.
    want(wake.enabled == 1 && (before + 3600..=after + 3602).contains(&at), format!(
        "the alarm is {} at {at}; the clock read {before} to {after}", wake.enabled
    ))?;
    let wakealarm = clock_file("wakealarm")?;
    want(wakealarm == format!("{at}\n"), format!("wakealarm {wakealarm:?}, RTC_WKALM_RD {at}"))?;
    let show = rtcwake(&["-m", "show"])?;
    want(show.0 == Some(0) && show.1.starts_with("alarm: on  "), format!("show with the alarm set: {show:?}"))?;
    let disable = rtcwake(&["-m", "disable"])?;
    want(disable == (Some(0), String::new()), format!("disable: {disable:?}"))?;
    want(wake_read(fd)?.enabled == 0, "disable turns the alarm off")?;
    off()
}

/// The clock's sysfs folder, and rtcwake over it. The alarm is an hour ahead,
/// set only until the case turns it off, and the case process then puts the
/// clock's own alarm back, off. The case does not ask for a sleep state or for
/// power off.
pub(super) fn rtcwake_class() -> CaseResult {
    let fd = open_rtc()?;
    let result = class_folder(fd).and_then(|()| held_device());
    if result.is_err() || firmware_clock(fd) {
        // A firmware clock has no alarm Breenix drives, so no wakealarm. Its
        // name tells it from a PL031 that has lost its alarm.
        let result = result.and_then(|()| clock_file("name"))
            .and_then(|name| want(name == "uefi\n", format!("the clock {name:?} refuses RTC_WKALM_RD")))
            .and_then(|()| refused("stat wakealarm", stat_ret(&format!("{CLOCK}/wakealarm")), ENOENT));
        close(fd);
        return result.map_err(CaseError::Fail);
    }
    let (saved, clock) = match saved_alarm(fd) {
        Ok(saved) => saved,
        Err(e) => { close(fd); return fail(e); }
    };
    let checks = as_account(None, || {
        let fd = open_rtc()?;
        let result = rtcwake_checks(fd);
        close(fd);
        result
    });
    let cleanup = alarm_cleanup(fd, &saved, &clock);
    close(fd);
    report(checks, cleanup)
}
