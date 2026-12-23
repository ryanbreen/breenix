use super::*;
use std::collections::BTreeMap;

/// A stand-in clock, sysfs, and power interface. It records what rtcwake
/// asks for; nothing here suspends or powers off anything.
struct Fake {
    now: i64,
    zone: Zone,
    files: BTreeMap<PathBuf, Vec<u8>>,
    /// Character devices by path, aliases included, and their numbers.
    devices: BTreeMap<PathBuf, (u64, u64)>,
    /// The number of the device the last pin held.
    pinned: Option<(u64, u64)>,
    /// A link another process changes just after the next pin.
    relink: Option<(PathBuf, (u64, u64))>,
    /// The number of every device opened, in order.
    opens: Vec<(u64, u64)>,
    rtc: io::Result<RtcTime>,
    alarm: RtcAlarm,
    alarm_error: Option<i32>,
    set_error: Option<i32>,
    calls: Vec<String>,
    shutdown: bool,
    records: Vec<u64>,
}

impl System for Fake {
    fn now(&self) -> i64 {
        self.now
    }
    fn zone(&self) -> Zone {
        self.zone.clone()
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.files.get(path).cloned().ok_or_else(|| io::Error::from_raw_os_error(2))
    }
    fn write(&mut self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.calls.push(format!("write {} {}", path.display(), String::from_utf8_lossy(data)));
        Ok(())
    }
    fn pin(&mut self, path: &Path) -> io::Result<Option<(u64, u64)>> {
        self.pinned = self.devices.get(path).copied();
        if self.pinned.is_none() && !self.files.contains_key(path) {
            return Err(io::Error::from_raw_os_error(2));
        }
        if let Some((link, number)) = self.relink.take() {
            self.devices.insert(link, number);
        }
        Ok(self.pinned)
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<String>> {
        let mut names: Vec<String> = self
            .files
            .keys()
            .filter_map(|p| p.strip_prefix(dir).ok()?.iter().next().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        names.dedup();
        if names.is_empty() {
            return Err(io::Error::from_raw_os_error(2));
        }
        Ok(names)
    }
    fn open(&mut self) -> io::Result<()> {
        let number = self.pinned.ok_or_else(|| io::Error::from_raw_os_error(9))?;
        self.opens.push(number);
        Ok(())
    }
    fn time(&mut self) -> io::Result<RtcTime> {
        self.calls.push("RTC_RD_TIME".into());
        match &self.rtc {
            Ok(t) => Ok(*t),
            Err(e) => Err(io::Error::from_raw_os_error(e.raw_os_error().unwrap())),
        }
    }
    fn alarm(&mut self) -> io::Result<RtcAlarm> {
        self.calls.push("RTC_WKALM_RD".into());
        match self.alarm_error {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Ok(self.alarm),
        }
    }
    fn set_alarm(&mut self, alarm: &RtcAlarm) -> io::Result<()> {
        self.calls.push(format!("RTC_WKALM_SET enabled={} tm={:?}", u8::from(alarm.enabled), alarm.time));
        if let Some(errno) = self.set_error {
            return Err(io::Error::from_raw_os_error(errno));
        }
        self.alarm = *alarm;
        Ok(())
    }
    fn wait(&mut self) -> io::Result<u64> {
        self.calls.push("read".into());
        if self.records.is_empty() {
            return Err(io::Error::from_raw_os_error(5));
        }
        Ok(self.records.remove(0))
    }
    fn sync(&mut self) {
        self.calls.push("sync".into());
    }
    fn shutdown(&mut self, dry: bool) -> io::Result<()> {
        if !self.shutdown {
            return Err(io::Error::from_raw_os_error(2));
        }
        self.calls.push(format!("shutdown dry={dry}"));
        Ok(())
    }
}

/// The clock the reference was observed with: the system at
/// 2026-12-22 20:41:36 UTC, the clock 2,496 seconds behind it.
fn fake() -> Fake {
    let mut files = BTreeMap::new();
    for (path, text) in [
        ("/etc/adjtime", "0.0 0 0.0\n0\nUTC\n"),
        ("/sys/class/rtc/rtc0/dev", "253:0\n"),
        ("/sys/class/rtc/rtc1/dev", "253:1\n"),
        ("/sys/class/rtc/rtc0/device/power/wakeup", "enabled\n"),
        ("/sys/power/state", "freeze mem disk\n"),
    ] {
        files.insert(PathBuf::from(path), text.as_bytes().to_vec());
    }
    Fake {
        now: 1_797_972_096,
        zone: Zone::utc(),
        files,
        devices: [("/dev/rtc0", (253, 0)), ("/dev/rtc1", (253, 1)), ("/dev/watchdog", (10, 130))]
            .into_iter()
            .map(|(p, n)| (PathBuf::from(p), n))
            .collect(),
        pinned: None,
        relink: None,
        opens: Vec::new(),
        rtc: Ok([0, 0, 20, 22, 11, 126, 2, 355, 0]),
        alarm: RtcAlarm { enabled: true, pending: false, time: [0, 10, 20, 22, 11, 126, 2, 355, 0] },
        alarm_error: None,
        set_error: None,
        calls: Vec::new(),
        shutdown: false,
        records: Vec::new(),
    }
}

fn call(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

const SET: &str = "RTC_WKALM_SET enabled=1 tm=[1, 1, 20, 22, 11, 126, -1, -1, -1]";
const DISABLE: &str = "RTC_WKALM_SET enabled=0 tm=[0, 10, 20, 22, 11, 126, 2, 355, 0]";
/// The alarm turned off again once spent: the clock returns the one set.
const SPENT: &str = "RTC_WKALM_SET enabled=0 tm=[1, 1, 20, 22, 11, 126, -1, -1, -1]";

#[test]
fn no_mode_sets_the_alarm_on_the_clocks_time() {
    let mut f = fake();
    let (status, out, err) = call(&mut f, &["-m", "no", "-s", "60"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, "rtcwake: wakeup using /dev/rtc0 at Tue Dec 22 20:01:01 2026\n");
    assert_eq!(f.calls, ["RTC_RD_TIME", SET]);
}

#[test]
fn verbose_output_shows_the_clock_arithmetic() {
    let (status, out, _) = call(&mut fake(), &["-m", "no", "-s", "60", "-v"]);
    assert_eq!(status, 0);
    let expected = "Using UTC time.
\tdelta   = 2496
\ttzone   = 0
\ttzname  = UTC
\tsystime = 1797972096, (UTC) Tue Dec 22 20:41:36 2026
\trtctime = 1797969600, (UTC) Tue Dec 22 20:00:00 2026
alarm 0, sys_time 1797972096, rtc_time 1797969600, seconds 60
rtcwake: wakeup using /dev/rtc0 at Tue Dec 22 20:01:01 2026
suspend mode: no; leaving
";
    assert_eq!(out, expected);
}

#[test]
fn absolute_times_are_system_times_and_may_not_be_past() {
    let mut f = fake();
    let (status, out, err) = call(&mut f, &["-m", "no", "-t", "1797970200"]);
    assert_eq!((status, out.as_str()), (1, ""));
    assert_eq!(err, "rtcwake: time doesn't go backward to Tue Dec 22 20:10:00 2026\n\n");
    assert_eq!(f.calls, ["RTC_RD_TIME"]);
    let (status, out, _) = call(&mut fake(), &["-m", "no", "--date", "2026-12-22 21:00:00"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup using /dev/rtc0 at Tue Dec 22 20:18:24 2026\n"));
    // A relative time is never refused, even a negative one.
    let (status, out, _) = call(&mut fake(), &["-m", "no", "-s", "-5"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup using /dev/rtc0 at Tue Dec 22 19:59:56 2026\n"));
}

#[test]
fn dates_take_the_documented_forms() {
    let at = |date: &str| {
        let (status, out, err) = call(&mut fake(), &["-m", "no", "-u", "--date", date]);
        (status, out.trim_end().rsplit(" at ").next().unwrap_or_default().to_owned(), err)
    };
    // Each is shown on the clock, 2,496 seconds behind the system.
    assert_eq!(at("+5min").1, "Tue Dec 22 20:05:00 2026");
    assert_eq!(at("+1 hour").1, "Tue Dec 22 21:00:00 2026");
    assert_eq!(at("tomorrow").1, "Tue Dec 22 23:18:24 2026");
    assert_eq!(at("2026-12-23").1, "Tue Dec 22 23:18:24 2026");
    assert_eq!(at("20261223010203").1, "Wed Dec 23 00:20:27 2026");
    assert_eq!(at("2026-12-23 01:02").1, "Wed Dec 23 00:20:24 2026");
    assert_eq!(at("23:59").1, "Tue Dec 22 23:17:24 2026");
    assert_eq!(at("now").1, "Tue Dec 22 20:00:00 2026");
    assert_eq!(at("@1797980000").1, "Tue Dec 22 22:11:44 2026");
    assert_eq!(at("yesterday"), (1, String::new(), "rtcwake: time doesn't go backward to Mon Dec 21 00:00:00 2026\n\n".into()));
    assert_eq!(at("garbage"), (1, String::new(), "rtcwake: invalid time value \"garbage\"\n".into()));
}

#[test]
fn show_reports_the_alarm_in_system_time() {
    let mut f = fake();
    assert_eq!(call(&mut f, &["-m", "show"]), (0, "alarm: on  Tue Dec 22 20:51:36 2026\n".into(), String::new()));
    assert_eq!(f.calls, ["RTC_RD_TIME", "RTC_WKALM_RD"]);
    let mut f = fake();
    f.alarm.enabled = false;
    assert_eq!(call(&mut f, &["-m", "show", "-n"]).1, "alarm: off\n");
    f.alarm_error = Some(25);
    let expected = (1, String::new(), "rtcwake: read rtc alarm failed: Inappropriate ioctl for device\n".into());
    assert_eq!(call(&mut f, &["-m", "show"]), expected);
}

#[test]
fn disable_keeps_the_alarm_time() {
    let mut f = fake();
    assert_eq!(call(&mut f, &["-m", "disable"]), (0, String::new(), String::new()));
    assert_eq!(f.calls, ["RTC_RD_TIME", "RTC_WKALM_RD", DISABLE]);
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-m", "disable", "-n", "-v"]);
    assert_eq!(status, 0);
    assert!(out.ends_with("seconds 0\nsuspend mode: disable; disabling alarm\n"));
    assert_eq!(f.calls, ["RTC_RD_TIME"]);
}

#[test]
fn sleep_modes_write_the_state_then_disable_the_alarm() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-m", "mem", "-s", "60"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup from \"mem\" using /dev/rtc0 at Tue Dec 22 20:01:01 2026\n"));
    assert_eq!(f.calls, ["RTC_RD_TIME", SET, "sync", "write /sys/power/state mem", "RTC_WKALM_RD", SPENT]);
    // The default mode is written as its name, as the reference writes it.
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-s", "60", "-v"]);
    assert_eq!(status, 0);
    assert!(out.ends_with("using /dev/rtc0 at Tue Dec 22 20:01:01 2026\nsuspend mode: suspend; suspending system\n"));
    assert!(f.calls.contains(&"write /sys/power/state suspend".to_owned()));
}

#[test]
fn a_dry_run_reads_the_clock_and_nothing_more() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-n", "-s", "60"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup from \"suspend\" using /dev/rtc0 at Tue Dec 22 20:01:01 2026\n"));
    assert_eq!(f.calls, ["RTC_RD_TIME"]);
    let mut f = fake();
    assert_eq!(call(&mut f, &["-m", "on", "-n", "-s", "60"]).0, 0);
    assert_eq!(f.calls, ["RTC_RD_TIME"]);
}

#[test]
fn modes_must_be_states_the_kernel_lists() {
    for mode in ["standby", "bogus", "Mem", "suspend"] {
        let expected = (1, String::new(), format!("rtcwake: unrecognized suspend state '{mode}'\n"));
        assert_eq!(call(&mut fake(), &["-m", mode, "-n", "-s", "60"]), expected);
    }
    let mut bare = fake();
    bare.files.remove(Path::new("/sys/power/state"));
    let expected = (1, String::new(), "rtcwake: unrecognized suspend state 'mem'\n".into());
    assert_eq!(call(&mut bare, &["-m", "mem", "-n", "-s", "60"]), expected);
    // The last mode given is the one used.
    let (status, out, _) = call(&mut fake(), &["-m", "no", "-s", "60", "-m", "mem", "-n"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup from \"mem\" using /dev/rtc0 at Tue Dec 22 20:01:01 2026\n"));
}

#[test]
fn list_modes_adds_rtcwakes_own() {
    assert_eq!(call(&mut fake(), &["--list-modes"]), (0, "freeze mem disk off no on disable show \n".into(), String::new()));
    let mut bare = fake();
    bare.files.remove(Path::new("/sys/power/state"));
    assert_eq!(call(&mut bare, &["--list-modes"]), (1, String::new(), "rtcwake: could not read: /sys/power/state\n".into()));
}

#[test]
fn off_disables_the_alarm_when_shutdown_cannot_be_found() {
    let mut f = fake();
    let (status, out, err) = call(&mut f, &["-m", "off", "-s", "60"]);
    assert_eq!(status, 127);
    assert_eq!(out, "rtcwake: wakeup from \"off\" using /dev/rtc0 at Tue Dec 22 20:01:01 2026\n");
    assert_eq!(err, "rtcwake: failed to find shutdown command: No such file or directory\n");
    assert_eq!(f.calls, ["RTC_RD_TIME", SET, "RTC_WKALM_RD", SPENT]);
    let mut f = fake();
    f.shutdown = true;
    assert_eq!(call(&mut f, &["-m", "off", "-s", "60", "-n"]).0, 0);
    assert_eq!(f.calls, ["RTC_RD_TIME", "shutdown dry=true"]);
}

#[test]
fn on_mode_reads_until_the_alarm_fires() {
    let mut f = fake();
    f.records = vec![0x10, 0x10, 0x120];
    let (status, out, _) = call(&mut f, &["-m", "on", "-s", "60", "-v"]);
    assert_eq!(status, 0);
    assert!(out.ends_with("suspend mode: on; reading rtc\n... /dev/rtc0: 010\n... /dev/rtc0: 010\n... /dev/rtc0: 120\n"));
    assert_eq!(f.calls, ["RTC_RD_TIME", SET, "read", "read", "read", "RTC_WKALM_RD", SPENT]);
}

#[test]
fn the_clock_must_be_allowed_to_wake_the_system() {
    let mut f = fake();
    f.files.remove(Path::new("/sys/class/rtc/rtc0/device/power/wakeup"));
    let expected = "rtcwake: cannot open /sys/class/rtc/rtc0/device/power/wakeup: No such file or directory\n\
                    rtcwake: /dev/rtc0 not enabled for wakeup events\n";
    for mode in ["mem", "off"] {
        assert_eq!(call(&mut f, &["-m", mode, "-s", "60", "-u"]), (1, String::new(), expected.into()), "{mode}");
    }
    f.files.insert("/sys/class/rtc/rtc0/device/power/wakeup".into(), b"disabled\n".to_vec());
    let expected = (1, String::new(), "rtcwake: /dev/rtc0 not enabled for wakeup events\n".into());
    assert_eq!(call(&mut f, &["-m", "mem", "-s", "60"]), expected);
    assert!(f.calls.is_empty(), "{:?}", f.calls);
}

#[test]
fn modes_that_do_not_sleep_need_no_permission_to_wake() {
    // sysfs-devices-power: a clock that cannot wake the system has no
    // wakeup file. Its alarm can still be set, shown, and turned off.
    let mut f = fake();
    f.files.remove(Path::new("/sys/class/rtc/rtc0/device/power/wakeup"));
    assert_eq!(call(&mut f, &["-m", "no", "-s", "60"]).0, 0);
    assert_eq!(call(&mut f, &["-m", "show"]), (0, "alarm: on  Tue Dec 22 20:42:37 2026\n".into(), String::new()));
    assert_eq!(call(&mut f, &["-m", "disable"]), (0, String::new(), String::new()));
    assert_eq!(call(&mut f, &["-m", "show"]), (0, "alarm: off\n".into(), String::new()));
}

#[test]
fn devices_are_named_under_dev() {
    let mut f = fake();
    let (status, out, _) = call(&mut f, &["-m", "no", "-s", "60", "-d", "rtc1"]);
    assert_eq!((status, out.as_str()), (0, "rtcwake: wakeup using rtc1 at Tue Dec 22 20:01:01 2026\n"));
    assert_eq!(f.opens, [(253, 1)]);
    let expected = (1, String::new(), "rtcwake: /dev/nosuch: unable to find device: No such file or directory\n".into());
    assert_eq!(call(&mut fake(), &["-d", "nosuch", "-m", "show", "-u"]), expected);
}

#[test]
fn only_a_real_time_clock_is_opened() {
    // Opening a watchdog starts it, so a device that is not one of the RTC
    // class's clocks, by any name, is refused before it is opened, in every
    // mode, dry runs included.
    let mut f = fake();
    f.devices.insert("/dev/misc-alias".into(), (10, 130));
    f.files.insert("/dev/notes".into(), Vec::new());
    for args in [
        &["-d", "watchdog", "-m", "show", "-u"][..],
        &["-d", "/dev/watchdog", "-n", "-s", "60", "-u"],
        &["-d", "misc-alias", "-m", "disable", "-u"],
        &["-d", "notes", "-m", "no", "-s", "60", "-u"],
    ] {
        let (status, out, err) = call(&mut f, args);
        let name = if args[1].starts_with('/') { args[1].to_owned() } else { format!("/dev/{}", args[1]) };
        assert_eq!((status, out.as_str()), (1, ""), "{args:?}");
        assert_eq!(err, format!("rtcwake: {name}: not a real-time clock\n"));
    }
    assert!(f.opens.is_empty(), "{:?}", f.opens);
    assert!(f.calls.is_empty(), "{:?}", f.calls);
    // An alias of a clock is that clock.
    f.devices.insert("/dev/rtc".into(), (253, 0));
    assert_eq!(call(&mut f, &["-d", "rtc", "-m", "no", "-s", "60"]).0, 0);
    assert_eq!(f.opens, [(253, 0)]);
    // With no RTC class to check against, nothing is a clock.
    let mut f = fake();
    f.files.retain(|p, _| !p.starts_with(RTC_CLASS));
    let expected = (1, String::new(), "rtcwake: /dev/rtc0: not a real-time clock\n".into());
    assert_eq!(call(&mut f, &["-m", "no", "-s", "60"]), expected);
    assert!(f.opens.is_empty());
}

#[test]
fn a_link_changed_after_the_check_is_not_followed() {
    // The device is held when it is checked, and only the held device is
    // opened, so moving the name to a watchdog in between opens the clock.
    let mut f = fake();
    f.devices.insert("/dev/rtc".into(), (253, 0));
    f.relink = Some(("/dev/rtc".into(), (10, 130)));
    assert_eq!(call(&mut f, &["-d", "rtc", "-m", "no", "-s", "60", "-u"]).0, 0);
    assert_eq!(f.devices[Path::new("/dev/rtc")], (10, 130));
    assert_eq!(f.opens, [(253, 0)]);
    // Moving a watchdog's name to a clock after the check opens nothing.
    let mut f = fake();
    f.devices.insert("/dev/rtc".into(), (10, 130));
    f.relink = Some(("/dev/rtc".into(), (253, 0)));
    let expected = (1, String::new(), "rtcwake: /dev/rtc: not a real-time clock\n".into());
    assert_eq!(call(&mut f, &["-d", "rtc", "-n", "-s", "60", "-u"]), expected);
    assert!(f.opens.is_empty(), "{:?}", f.opens);
}

/// A directory this run creates and removes. An existing one is another
/// run's, whatever its name, so the next name is tried.
#[cfg(target_os = "linux")]
struct Scratch(std::path::PathBuf);

#[cfg(target_os = "linux")]
impl Scratch {
    fn new() -> Self {
        for n in 0..10_000 {
            let dir = std::env::temp_dir().join(format!("rtcwake-pin-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Scratch(dir),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{}: {e}", dir.display()),
            }
        }
        panic!("no free scratch directory name");
    }
}

#[cfg(target_os = "linux")]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The host holds a device through a link and opens that device, after
/// the link has moved to another one.
#[cfg(target_os = "linux")]
#[test]
fn the_host_opens_the_device_it_held() {
    use std::os::unix::fs::{symlink, MetadataExt};
    let dir = Scratch::new();
    let link = dir.0.join("dev");
    symlink("/dev/null", &link).unwrap();
    let mut host = Host::default();
    let null = std::fs::metadata("/dev/null").unwrap().rdev();
    assert_eq!(host.pin(&link).unwrap(), Some(split(null)));
    std::fs::remove_file(&link).unwrap();
    symlink("/dev/zero", &link).unwrap();
    host.open().unwrap();
    assert_eq!(host.rtc.as_ref().unwrap().metadata().unwrap().rdev(), null);
    assert_eq!(host.pin(&dir.0).unwrap(), None);
}

#[test]
fn a_missing_adjtime_file_means_utc() {
    let mut f = fake();
    f.files.remove(Path::new("/etc/adjtime"));
    let expected = (
        1,
        "rtcwake: assuming RTC uses UTC ...\n".into(),
        "rtcwake: must provide wake time (see --seconds, --time and --date options)\n".into(),
    );
    assert_eq!(call(&mut f, &["-m", "no"]), expected);
    assert_eq!(call(&mut f, &["-m", "no", "-u", "-s", "0"]).1, "");
}

#[test]
fn a_local_clock_is_read_in_the_local_zone() {
    let mut f = fake();
    f.zone = Zone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    f.files.insert("/etc/adjtime".into(), b"0.0 0 0.0\n0\nLOCAL\n".to_vec());
    // The clock reads 15:00 local, 20:00 UTC: the same instant as before.
    f.rtc = Ok([0, 0, 15, 22, 11, 126, 2, 355, 0]);
    let (status, out, _) = call(&mut f, &["-m", "no", "-s", "60", "-v"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Using local time.\n\tdelta   = 2496\n\ttzone   = 18000\n\ttzname  = EST\n"));
    assert!(out.contains("wakeup using /dev/rtc0 at Tue Dec 22 15:01:01 2026\n"));
    assert!(f.calls.contains(&"RTC_WKALM_SET enabled=1 tm=[1, 1, 15, 22, 11, 126, -1, -1, -1]".to_owned()));
}

#[test]
fn clock_errors_are_reported() {
    let mut f = fake();
    f.rtc = Err(io::Error::from_raw_os_error(5));
    let expected = (1, String::new(), "rtcwake: read rtc time failed: Input/output error\n".into());
    assert_eq!(call(&mut f, &["-m", "no", "-s", "60"]), expected);
    let mut f = fake();
    f.set_error = Some(22);
    let expected = (1, String::new(), "rtcwake: set rtc wake alarm failed: Invalid argument\n".into());
    assert_eq!(call(&mut f, &["-m", "no", "-s", "60"]), expected);
}

#[test]
fn arguments_are_checked_as_the_reference_checks_them() {
    let refused = |args: &[&str]| call(&mut fake(), args).2;
    assert_eq!(refused(&["-s", "1x"]), "rtcwake: invalid seconds argument: '1x'\n");
    assert_eq!(refused(&["-t", "1797980000x"]), "rtcwake: invalid time argument: '1797980000x'\n");
    assert_eq!(refused(&["-s", "60", "-t", "1797980000"]), "rtcwake: mutually exclusive arguments: --seconds --time --date\n");
    assert_eq!(refused(&["-l", "-u", "-m", "show"]), "rtcwake: mutually exclusive arguments: --auto --local --utc\n");
    assert_eq!(refused(&["-z"]), "rtcwake: invalid option -- 'z'\nTry 'rtcwake --help' for more information.\n");
    // Repeating one option is no conflict, and operands are ignored.
    assert_eq!(call(&mut fake(), &["-m", "no", "-u", "-u", "-s", "1", "-s", "60", "extra"]).0, 0);
}

#[test]
fn broken_down_times_round_trip() {
    for t in [0, 951_782_400, 1_797_969_600, 4_102_444_800, -86_400] {
        assert_eq!(utc_seconds(&broken_down(&Zone::utc(), false, t)), t);
    }
    assert_eq!(broken_down(&Zone::utc(), false, 951_782_400)[..6], [0, 0, 0, 29, 1, 100]);
}
