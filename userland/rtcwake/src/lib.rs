//! rtcwake(8): set a real-time clock's wake alarm, and enter a sleep state
//! until it fires.
//!
//! The alarm goes through rtc(4)'s RTC_WKALM_SET and RTC_WKALM_RD requests,
//! the clock's time through RTC_RD_TIME, and sleep through sysfs's
//! /sys/power/state, which lists the states the kernel offers. Before a
//! sleep or `off`, rtcwake checks that the clock may wake the system, in
//! /sys/class/rtc/NAME/device/power/wakeup. Where a kernel lacks any of
//! these, rtcwake reports the error the call returned.
//!
//! The order of the checks, the messages, and the arithmetic follow the
//! reference as observed with a stand-in clock, less its wakeup check in
//! `show` and `disable` (see the suite's README).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_sys::klog::{RtcAlarm, RtcTime};
use bu_time::{Timestamp, Zone};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "rtcwake";
const HELP: &str = "
Usage:
 rtcwake [options]

Enter a system sleep state until a specified wakeup time.

Options:
 -a, --auto               reads the clock mode from adjust file (default)
 -A, --adjfile <file>     specifies the path to the adjust file
                            the default is /etc/adjtime
     --date <timestamp>   date time of timestamp to wake
 -d, --device <device>    select rtc device (rtc0|rtc1|...)
 -n, --dry-run            does everything, but suspend
 -l, --local              RTC uses local timezone
     --list-modes         list available modes
 -m, --mode <mode>        standby|mem|... sleep mode
 -s, --seconds <seconds>  seconds to sleep
 -t, --time <time_t>      time to wake
 -u, --utc                RTC uses UTC
 -v, --verbose            verbose messages

 -h, --help               display this help
 -V, --version            display version

For more details see rtcwake(8).
";
const POWER_STATE: &str = "/sys/power/state";
const ADJTIME: &str = "/etc/adjtime";
/// Modes that are rtcwake's own rather than states /sys/power/state lists.
const OWN_MODES: [&str; 5] = ["off", "no", "on", "disable", "show"];
/// rtc(4): the alarm-fired bit of the interrupt record a read returns.
const RTC_AF: u64 = 0x20;

/// What rtcwake asks of the system: the clock, files, and power.
pub trait System {
    /// The system time, in seconds since the epoch.
    fn now(&self) -> i64;
    /// The local time zone, for times shown and a clock kept in local time.
    fn zone(&self) -> Zone;
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// Write a sysfs file; for /sys/power/state this sleeps until a wakeup.
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()>;
    /// Hold the file `path` names, following links, without opening it, and
    /// give the major and minor numbers of the character device held;
    /// `None` for any other file.
    fn pin(&mut self, path: &Path) -> io::Result<Option<(u64, u64)>>;
    /// The names in a directory.
    fn list(&self, dir: &Path) -> io::Result<Vec<String>>;
    /// Open the file `pin` holds, whatever its path names by now, as the
    /// clock device the calls below use.
    fn open(&mut self) -> io::Result<()>;
    fn time(&mut self) -> io::Result<RtcTime>;
    fn alarm(&mut self) -> io::Result<RtcAlarm>;
    fn set_alarm(&mut self, alarm: &RtcAlarm) -> io::Result<()>;
    /// Wait for the clock's next interrupt record (read(2) on the device).
    fn wait(&mut self) -> io::Result<u64>;
    fn sync(&mut self);
    /// Find the shutdown command, and unless `dry` run it to power off.
    fn shutdown(&mut self, dry: bool) -> io::Result<()>;
}

#[derive(Default)]
pub struct Host {
    pinned: Option<File>,
    rtc: Option<File>,
}

impl Host {
    fn rtc(&self) -> io::Result<&File> {
        self.rtc.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

impl System for Host {
    fn now(&self) -> i64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        }
    }
    fn zone(&self) -> Zone {
        let tz = std::env::var("TZ").ok();
        Zone::load(tz.as_deref()).unwrap_or_else(|_| Zone::utc())
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        std::fs::OpenOptions::new().write(true).open(path)?.write_all(data)
    }
    /// open(2): O_PATH resolves the path and holds the file without opening
    /// the file itself, so no driver sees an open; fstat(2) works on the
    /// descriptor. Without O_PATH there is no way to hold the device
    /// unopened, so no file is taken for a clock.
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    fn pin(&mut self, path: &Path) -> io::Result<Option<(u64, u64)>> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
        self.pinned = None;
        let held = File::options().read(true).custom_flags(bu_sys::OpenFlags::PATH as i32).open(path)?;
        let meta = held.metadata()?;
        self.pinned = Some(held);
        Ok(meta.file_type().is_char_device().then(|| split(meta.rdev())))
    }
    #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
    fn pin(&mut self, path: &Path) -> io::Result<Option<(u64, u64)>> {
        std::fs::metadata(path).map(|_| None)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<String>> {
        std::fs::read_dir(dir)?
            .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect()
    }
    /// proc(5): /proc/self/fd/N names the file descriptor N holds, not the
    /// path that was resolved, so opening it opens the pinned file, with the
    /// permission checks of a new open. Where that name is missing, the
    /// open fails and nothing else is opened.
    fn open(&mut self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let held = self.pinned.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        self.rtc = Some(File::open(format!("/proc/self/fd/{}", held.as_raw_fd()))?);
        Ok(())
    }
    fn time(&mut self) -> io::Result<RtcTime> {
        bu_sys::klog::rtc_read(self.rtc()?.as_fd())
    }
    fn alarm(&mut self) -> io::Result<RtcAlarm> {
        bu_sys::klog::rtc_alarm_read(self.rtc()?.as_fd())
    }
    fn set_alarm(&mut self, alarm: &RtcAlarm) -> io::Result<()> {
        bu_sys::klog::rtc_alarm_set(self.rtc()?.as_fd(), alarm)
    }
    fn wait(&mut self) -> io::Result<u64> {
        // rtc(4): each read returns one unsigned long.
        let mut record = [0; size_of::<usize>()];
        self.rtc()?.read_exact(&mut record)?;
        Ok(usize::from_ne_bytes(record) as u64)
    }
    fn sync(&mut self) {
        bu_sys::sync_storage();
    }
    fn shutdown(&mut self, dry: bool) -> io::Result<()> {
        use std::os::unix::process::CommandExt;
        let found = ["/sbin/shutdown", "/usr/sbin/shutdown", "/bin/shutdown", "/usr/bin/shutdown"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if dry {
            return Ok(());
        }
        Err(std::process::Command::new(found).args(["-h", "-P", "now"]).exec())
    }
}

/// major(3) and minor(3) of a Linux dev_t, as the rust-lang libc crate's
/// bindings define them (the same split as userland/stat).
#[cfg(any(target_os = "linux", target_os = "breenix"))]
fn split(dev: u64) -> (u64, u64) {
    (((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000), (dev & 0xff) | ((dev >> 12) & 0xffff_ff00))
}

/// sysfs-class-rtc: each clock is a directory here whose `dev` file holds
/// its `MAJOR:MINOR`.
const RTC_CLASS: &str = "/sys/class/rtc";

/// Hold the file `path` names and say whether it is a real-time clock,
/// decided without opening it: opening another device can have effects of
/// its own (opening a watchdog starts its timer), so the held device's
/// number, through any link, must be one the RTC class lists. Only the held
/// file is opened later, so a link changed after this check changes nothing.
fn pin_clock(system: &mut dyn System, path: &Path) -> io::Result<bool> {
    let Some((major, minor)) = system.pin(path)? else { return Ok(false) };
    let number = format!("{major}:{minor}");
    let Ok(names) = system.list(Path::new(RTC_CLASS)) else { return Ok(false) };
    Ok(names.iter().any(|name| {
        system
            .read(&Path::new(RTC_CLASS).join(name).join("dev"))
            .is_ok_and(|text| String::from_utf8_lossy(&text).trim() == number)
    }))
}

/// How the clock keeps time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    Auto,
    Local,
    Utc,
}

struct Options {
    adjfile: PathBuf,
    scale: Scale,
    device: OsString,
    dry: bool,
    mode: String,
    seconds: i64,
    alarm: i64,
    verbose: bool,
}

fn fail(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}");
    1
}

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

fn error_text(e: &io::Error) -> String {
    bu_diag::file_error(e)
}

/// Days since the epoch of a proleptic Gregorian date (month 1 to 12, any day).
fn days(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468 + day - 1
}

/// The epoch second a broken-down time names on a UTC clock, normalized as
/// timegm(3) normalizes out-of-range fields.
fn utc_seconds(t: &RtcTime) -> i64 {
    let day = days(i64::from(t[5]) + 1900, i64::from(t[4]) + 1, i64::from(t[3]));
    day * 86_400 + i64::from(t[2]) * 3600 + i64::from(t[1]) * 60 + i64::from(t[0])
}

/// The zone's offset east of UTC at `t`, in seconds.
fn offset(zone: &Zone, t: i64) -> i64 {
    let Ok(stamp) = Timestamp::new(t, 0) else { return 0 };
    let Ok(text) = zone.format(stamp, "%z") else { return 0 };
    let sign = if text.starts_with('-') { -1 } else { 1 };
    let digits = text.trim_start_matches(['+', '-']);
    let hours: i64 = digits.get(..2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let minutes: i64 = digits.get(2..4).and_then(|s| s.parse().ok()).unwrap_or(0);
    sign * (hours * 3600 + minutes * 60)
}

/// The epoch second of a broken-down clock time on the given scale.
fn seconds_of(zone: &Zone, local: bool, t: &RtcTime) -> i64 {
    let wall = utc_seconds(t);
    if !local {
        return wall;
    }
    let guess = wall - offset(zone, wall);
    wall - offset(zone, guess)
}

/// The broken-down time rtc(4) takes for `t`, with the fields the clock
/// does not keep (weekday, day of year, daylight flag) unset.
fn broken_down(zone: &Zone, local: bool, t: i64) -> RtcTime {
    let wall = if local { t + offset(zone, t) } else { t };
    let (day, second) = (wall.div_euclid(86_400), wall.rem_euclid(86_400));
    // Civil date from days (the inverse of `days`).
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let mday = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    [
        (second % 60) as i32,
        (second / 60 % 60) as i32,
        (second / 3600) as i32,
        mday as i32,
        (month - 1) as i32,
        (year - 1900) as i32,
        -1,
        -1,
        -1,
    ]
}

/// ctime(3)'s form, with its newline.
fn ctime(zone: &Zone, t: i64) -> String {
    Timestamp::new(t, 0)
        .ok()
        .and_then(|s| zone.format(s, "%a %b %e %H:%M:%S %Y").ok())
        .map_or_else(|| format!("{t}\n"), |s| s + "\n")
}

/// The zone's standard offset west of UTC and its name, as tzset(3) sets
/// timezone and tzname[0]: of this year's January and July offsets, the
/// one further west, since daylight time moves clocks east.
fn standard(zone: &Zone, now: i64) -> (i64, String) {
    let year = broken_down(&Zone::utc(), false, now)[5];
    let january = utc_seconds(&[0, 0, 12, 1, 0, year, 0, 0, 0]);
    let july = utc_seconds(&[0, 0, 12, 1, 6, year, 0, 0, 0]);
    let t = if offset(zone, july) < offset(zone, january) { july } else { january };
    let name = Timestamp::new(t, 0).ok().and_then(|s| zone.format(s, "%Z").ok()).unwrap_or_default();
    (-offset(zone, t), name)
}

/// The --date forms the reference documents: YYYYMMDDhhmmss, a date and
/// time, a time today, today, tomorrow, yesterday, now, @seconds, and
/// offsets such as +5min or -1 hour.
fn wake_date(zone: &Zone, text: &str, now: i64) -> Option<i64> {
    let s = text.trim();
    let at = Timestamp::new(now, 0).ok()?;
    if matches!(s, "today" | "tomorrow" | "yesterday") {
        return zone.parse(&format!("{s} 00:00:00"), at).ok().map(Timestamp::seconds);
    }
    if s.len() == 14 && s.bytes().all(|b| b.is_ascii_digit()) {
        let (date, seconds) = s.split_at(12);
        return zone.parse_numeric(&format!("{date}.{seconds}"), at, true).ok().map(Timestamp::seconds);
    }
    let offset = s.strip_suffix(" ago").unwrap_or(s);
    if s.ends_with(" ago") || offset.starts_with(['+', '-']) {
        let scale = match offset.as_bytes().last() {
            Some(b's') => Some(1),
            Some(b'm') => Some(60),
            Some(b'h') => Some(3600),
            Some(b'd') => Some(86_400),
            Some(b'w') => Some(604_800),
            _ => None,
        };
        if let Some(scale) = scale {
            if let Ok(n) = offset[..offset.len() - 1].parse::<i64>() {
                let sign = if s.ends_with(" ago") { -1 } else { 1 };
                return now.checked_add(n.checked_mul(scale * sign)?);
            }
        }
    }
    zone.parse(s, at).ok().map(Timestamp::seconds)
}

/// The states /sys/power/state lists.
fn power_states(system: &dyn System) -> Option<Vec<String>> {
    let text = system.read(Path::new(POWER_STATE)).ok()?;
    Some(String::from_utf8_lossy(&text).split_whitespace().map(str::to_owned).collect())
}

fn signed(text: &OsString, what: &str) -> Result<i64, String> {
    let s = text.to_string_lossy();
    let trimmed = s.trim_start();
    let digits = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid {what} argument: '{s}'"));
    }
    trimmed
        .parse::<i64>()
        .map_err(|_| format!("invalid {what} argument: '{s}': Numerical result out of range"))
}

pub fn run(args: &[OsString], system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("adjfile", Some('A'), Required),
        Spec::new("auto", Some('a'), Flag),
        Spec::new("date", None, Required),
        Spec::new("device", Some('d'), Required),
        Spec::new("local", Some('l'), Flag),
        Spec::new("list-modes", None, Flag),
        Spec::new("mode", Some('m'), Required),
        Spec::new("dry-run", Some('n'), Flag),
        Spec::new("seconds", Some('s'), Required),
        Spec::new("time", Some('t'), Required),
        Spec::new("utc", Some('u'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let parsed = match bu_opt::parse_native(&table, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let zone = system.zone();
    let now = system.now();
    let mut o = Options {
        adjfile: PathBuf::from(ADJTIME),
        scale: Scale::Auto,
        device: OsString::from("/dev/rtc0"),
        dry: false,
        mode: "suspend".into(),
        seconds: 0,
        alarm: 0,
        verbose: false,
    };
    // Each group's options exclude the group's others, but not themselves.
    let (mut when, mut how): (Option<&str>, Option<&str>) = (None, None);
    for option in &parsed.options {
        let value = option.value.map(OsString::from).unwrap_or_default();
        let group = match option.name {
            "seconds" | "time" | "date" => Some((&mut when, "--seconds --time --date")),
            "auto" | "local" | "utc" => Some((&mut how, "--auto --local --utc")),
            _ => None,
        };
        if let Some((seen, names)) = group {
            if seen.is_some_and(|s| s != option.name) {
                return fail(err, format_args!("mutually exclusive arguments: {names}"));
            }
            *seen = Some(option.name);
        }
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "adjfile" => o.adjfile = PathBuf::from(value),
            "auto" => o.scale = Scale::Auto,
            "local" => o.scale = Scale::Local,
            "utc" => o.scale = Scale::Utc,
            "date" => match value.to_str().and_then(|s| wake_date(&zone, s, now)) {
                Some(t) => o.alarm = t,
                None => return fail(err, format_args!("invalid time value \"{}\"", value.to_string_lossy())),
            },
            "device" => o.device = value,
            "list-modes" => {
                let Some(states) = power_states(system) else {
                    return fail(err, format_args!("could not read: {POWER_STATE}"));
                };
                let mut line = String::new();
                for mode in states.iter().map(String::as_str).chain(OWN_MODES) {
                    line.push_str(mode);
                    line.push(' ');
                }
                let _ = writeln!(out, "{line}");
                return 0;
            }
            "mode" => {
                let mode = value.to_string_lossy().into_owned();
                let known = OWN_MODES.contains(&mode.as_str())
                    || power_states(system).is_some_and(|s| s.contains(&mode));
                if !known {
                    return fail(err, format_args!("unrecognized suspend state '{mode}'"));
                }
                o.mode = mode;
            }
            "dry-run" => o.dry = true,
            "seconds" => match signed(&value, "seconds") {
                Ok(n) => o.seconds = n,
                Err(message) => return fail(err, message),
            },
            "time" => match signed(&value, "time") {
                Ok(n) => o.alarm = n,
                Err(message) => return fail(err, message),
            },
            "verbose" => o.verbose = true,
            _ => unreachable!(),
        }
    }
    wake(&o, &zone, now, system, out, err)
}

/// Everything after the options: the clock scale, the device, and the mode.
fn wake(o: &Options, zone: &Zone, now: i64, system: &mut dyn System, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let local = match o.scale {
        Scale::Local => true,
        Scale::Utc => false,
        Scale::Auto => match system.read(&o.adjfile) {
            // hwclock(8): the third line says UTC or LOCAL.
            Ok(text) => text.split(|&b| b == b'\n').nth(2).is_some_and(|l| l.starts_with(b"LOCAL")),
            Err(_) => {
                let _ = writeln!(out, "{NAME}: assuming RTC uses UTC ...");
                false
            }
        },
    };
    if o.verbose {
        let _ = writeln!(out, "{}", if local { "Using local time." } else { "Using UTC time." });
    }
    let mode = o.mode.as_str();
    if !matches!(mode, "show" | "disable") && o.seconds == 0 && o.alarm == 0 {
        return fail(err, "must provide wake time (see --seconds, --time and --date options)");
    }
    let given = Path::new(&o.device);
    let path = if given.is_absolute() { given.to_owned() } else { Path::new("/dev").join(given) };
    let shown = path.display();
    match pin_clock(system, &path) {
        Ok(true) => (),
        Ok(false) => return fail(err, format_args!("{shown}: not a real-time clock")),
        Err(e) => return fail(err, format_args!("{shown}: unable to find device: {}", error_text(&e))),
    }
    if let Err(e) = system.open() {
        return fail(err, format_args!("{shown}: unable to find device: {}", error_text(&e)));
    }
    // Only a mode that leaves the system asleep or off needs the clock to wake
    // it. sysfs-devices-power: a device that cannot has no wakeup file.
    if !matches!(mode, "no" | "on" | "show" | "disable") {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let wakeup = format!("/sys/class/rtc/{name}/device/power/wakeup");
        let enabled = match system.read(Path::new(&wakeup)) {
            Ok(text) => text.starts_with(b"enabled"),
            Err(e) => {
                let _ = writeln!(err, "{NAME}: cannot open {wakeup}: {}", error_text(&e));
                false
            }
        };
        if !enabled {
            return fail(err, format_args!("{shown} not enabled for wakeup events"));
        }
    }
    let rtc = match system.time() {
        Ok(t) => seconds_of(zone, local, &t),
        Err(e) => return fail(err, format_args!("read rtc time failed: {}", error_text(&e))),
    };
    let delta = now - rtc;
    if o.verbose {
        let (west, name) = standard(zone, now);
        let utc = Zone::utc();
        let _ = write!(
            out,
            "\tdelta   = {delta}\n\ttzone   = {west}\n\ttzname  = {name}\n\
             \tsystime = {now}, (UTC) {}\trtctime = {rtc}, (UTC) {}\
             alarm {}, sys_time {now}, rtc_time {rtc}, seconds {}\n",
            ctime(&utc, now),
            ctime(&utc, rtc),
            o.alarm,
            o.seconds,
        );
    }
    let verbose = |out: &mut dyn Write, what: &str| {
        if o.verbose {
            let _ = writeln!(out, "suspend mode: {mode}; {what}");
        }
    };
    match mode {
        "show" => {
            verbose(out, "printing alarm info");
            return match system.alarm() {
                Ok(alarm) if alarm.enabled => {
                    let at = seconds_of(zone, local, &alarm.time) + delta;
                    let _ = write!(out, "alarm: on  {}", ctime(zone, at));
                    0
                }
                Ok(_) => {
                    let _ = writeln!(out, "alarm: off");
                    0
                }
                Err(e) => fail(err, format_args!("read rtc alarm failed: {}", error_text(&e))),
            };
        }
        "disable" => {
            verbose(out, "disabling alarm");
            return if o.dry { 0 } else { disable(system, err) };
        }
        _ => (),
    }
    // An absolute time is system time and may not be past. A relative one
    // is a second later than asked, as the reference sets it.
    let system_alarm = if o.alarm != 0 {
        if o.alarm < now {
            let _ = writeln!(err, "{NAME}: time doesn't go backward to {}", ctime(zone, o.alarm));
            return 1;
        }
        o.alarm
    } else {
        now + o.seconds + 1
    };
    // The clock's own time for it.
    let alarm = system_alarm - delta;
    if !o.dry {
        let record = RtcAlarm { enabled: true, pending: false, time: broken_down(zone, local, alarm) };
        if let Err(e) = system.set_alarm(&record) {
            return fail(err, format_args!("set rtc wake alarm failed: {}", error_text(&e)));
        }
    }
    let device = o.device.to_string_lossy();
    let at = ctime(zone, alarm);
    let _ = if matches!(mode, "no" | "on") {
        write!(out, "{NAME}: wakeup using {device} at {at}")
    } else {
        write!(out, "{NAME}: wakeup from \"{mode}\" using {device} at {at}")
    };
    let _ = out.flush();
    let mut status = 0;
    match mode {
        "no" => {
            verbose(out, "leaving");
            return 0;
        }
        "on" => {
            verbose(out, "reading rtc");
            if !o.dry {
                loop {
                    match system.wait() {
                        Ok(record) => {
                            if o.verbose {
                                let _ = writeln!(out, "... {shown}: {record:03x}");
                                let _ = out.flush();
                            }
                            if record & RTC_AF != 0 {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = writeln!(err, "{NAME}: {shown}: read failed: {}", error_text(&e));
                            status = 1;
                            break;
                        }
                    }
                }
            }
        }
        "off" => {
            if let Err(e) = system.shutdown(o.dry) {
                let _ = writeln!(err, "{NAME}: failed to find shutdown command: {}", error_text(&e));
                status = 127;
            }
        }
        _ => {
            verbose(out, "suspending system");
            let _ = out.flush();
            if !o.dry {
                system.sync();
                if let Err(e) = system.write(Path::new(POWER_STATE), mode.as_bytes()) {
                    let _ = writeln!(err, "{NAME}: write error: {POWER_STATE}: {}", error_text(&e));
                    status = 1;
                }
            }
        }
    }
    // Once the system is back, or the alarm has fired, the alarm is spent.
    if !o.dry {
        let disabled = disable(system, err);
        if status == 0 {
            status = disabled;
        }
    }
    status
}

/// Turn the alarm off, keeping the time it holds.
fn disable(system: &mut dyn System, err: &mut dyn Write) -> u8 {
    let mut alarm = match system.alarm() {
        Ok(alarm) => alarm,
        Err(e) => return fail(err, format_args!("read rtc alarm failed: {}", error_text(&e))),
    };
    alarm.enabled = false;
    match system.set_alarm(&alarm) {
        Ok(()) => 0,
        Err(e) => fail(err, format_args!("disable rtc alarm interrupt failed: {}", error_text(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Host::default(), &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
