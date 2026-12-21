//! hwclock(8)
#![forbid(unsafe_code)]
mod adj;
use bu_opt::{Arg::*, Spec};
use bu_sys::klog::{rtc_read, rtc_set, RtcTime};
use bu_time::{Timestamp, Zone};
use std::path::Path;
use std::{ffi::OsString, io::Write};
use std::{
    fs::File,
    os::fd::AsFd,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(argv, &mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"hwclock: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    };
    out.finish(&bu_diag::Diagnostics(env!("CARGO_PKG_NAME")), status)
}
fn run(argv: impl Iterator<Item = OsString>, out: &mut bu_diag::Reports) -> Result<(), OsString> {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("show", Some('r'), Flag),
            Spec::new("hctosys", Some('s'), Flag),
            Spec::new("systohc", Some('w'), Flag),
            Spec::new("utc", Some('u'), Flag),
            Spec::new("rtc", Some('f'), Required),
            Spec::new("test", None, Flag),
            Spec::new("noadjfile", None, Flag),
            Spec::new("adjust", Some('a'), Flag),
            Spec::new("localtime", Some('l'), Flag),
            Spec::new("verbose", Some('v'), Flag),
            Spec::new("debug", Some('D'), Flag),
            Spec::new("get", None, Flag),
            Spec::new("set", None, Flag),
            Spec::new("predict", None, Flag),
            Spec::new("systz", None, Flag),
            Spec::new("directisa", None, Flag),
            Spec::new("vl-read", None, Flag),
            Spec::new("vl-clear", None, Flag),
            Spec::new("getepoch", None, Flag),
            Spec::new("setepoch", None, Flag),
            Spec::new("update-drift", None, Flag),
            Spec::new("date", None, Required),
            Spec::new("adjfile", None, Required),
            Spec::new("delay", None, Required),
            Spec::new("param-get", None, Required),
            Spec::new("param-set", None, Required),
            Spec::new("param-index", None, Required),
            Spec::new("epoch", None, Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )?;
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                out.line(format_args!("Usage: hwclock [FUNCTION] [-u|-l] [-f DEVICE] [--test]\n-r --show reads the RTC. --get corrects drift. -a --adjust corrects the RTC.\n-s --hctosys sets system time. -w --systohc copies it to the RTC.\n--set or --predict takes --date=TIME. --delay=SECONDS selects the write phase.\n-u --utc or -l --localtime selects the RTC scale. -f --rtc selects its device.\n--adjfile=PATH selects drift data. --noadjfile disables it. --update-drift recalibrates.\n-v --verbose or -D --debug explains the action. --test prevents writes."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("hwclock", env!("CARGO_PKG_VERSION"))
                ));
                return Ok(());
            }
            _ => {}
        }
    }
    let mut action = None;
    let has = |key| parsed.options.iter().any(|o| o.name == key);
    let value = |key| {
        parsed
            .options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    if !parsed.operands.is_empty() {
        return Err("unexpected argument".into());
    }
    for opt in &parsed.options {
        match opt.name {
            "show" | "get" | "adjust" | "predict" | "set" | "hctosys" | "systohc" => {
                if action.replace(opt.name).is_some_and(|a| a != opt.name) {
                    return Err("mutually exclusive arguments: --adjust --show --hctosys --systohc --get --predict --set --systz".into());
                }
            }
            // Breenix rtc_ioctl implements RTC_RD_TIME and RTC_SET_TIME only.
            "vl-read" | "vl-clear" | "param-get" | "param-set" | "param-index" | "directisa"
            | "systz" | "getepoch" | "setepoch" | "epoch" => {
                return Err(format!(
                    "--{} is not supported by the Breenix clock interface",
                    opt.name
                )
                .into())
            }
            _ => (),
        }
    }
    let action = action.unwrap_or("show");
    let dry = has("test");
    let verbose = dry || has("verbose") || has("debug");
    let update = has("update-drift");
    if has("localtime") && has("utc") {
        return Err("mutually exclusive arguments: --localtime --utc".into());
    }
    if has("noadjfile") && !has("localtime") && !has("utc") {
        return Err("With --noadjfile, you must specify either --utc or --localtime".into());
    }
    if has("noadjfile") && (has("adjfile") || update || matches!(action, "adjust" | "predict")) {
        return Err("--noadjfile conflicts with drift options".into());
    }
    if update && !matches!(action, "set" | "systohc") {
        return Err("--update-drift requires --set or --systohc".into());
    }
    if matches!(action, "set" | "predict") != has("date") {
        return Err("--date is required for --set or --predict".into());
    }
    let path = (!has("noadjfile")).then(|| {
        value("adjfile")
            .map(Path::new)
            .unwrap_or(Path::new("/etc/adjtime"))
    });
    let mut adj = adj::Adj::load(path)?;
    if has("localtime") || has("utc") {
        adj.local = has("localtime")
    }
    let tz = std::env::var_os("TZ");
    let local = Zone::load(
        tz.as_ref()
            .map(|v| v.to_str().ok_or("invalid TZ"))
            .transpose()?,
    )
    .map_err(|_| "invalid TZ")?;
    let utc = Zone::utc();
    let scale = if adj.local { &local } else { &utc };
    if verbose {
        out.line(format_args!(
            "hwclock: RTC uses {}",
            if adj.local { "LOCAL" } else { "UTC" }
        ))
    }
    if dry {
        out.line(format_args!("hwclock: test mode, no changes will be made"));
    }
    let now = || {
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| OsString::from(e.to_string()))?;
        Timestamp::new(d.as_secs() as i64, d.subsec_nanos())
            .map_err(|_| OsString::from("system time out of range"))
    };
    let initial = now()?;
    let start = Instant::now();
    let date = value("date")
        .map(|v| {
            v.to_str()
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| local.parse(s, initial).ok())
                .ok_or_else(|| {
                    let mut e = OsString::from("invalid --date: ");
                    e.push(v);
                    e
                })
        })
        .transpose()?;
    let delay = value("delay")
        .map(|v| {
            v.to_str()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|d| (0.0..=1.0).contains(d))
                .ok_or("invalid --delay")
        })
        .transpose()?
        .unwrap_or(0.);
    let display = |t| {
        local
            .format(t, "%F %T.%6N%:z")
            .map_err(|_| "cannot format local time")
    };
    if action == "predict" {
        out.line(format_args!(
            "{}",
            display(adj.apply(date.ok_or("missing --date")?, true)?)?
        ));
        return Ok(());
    }
    let device = value("rtc").unwrap_or_else(|| std::ffi::OsStr::new("/dev/rtc0"));
    let file = File::open(device).map_err(|e| {
        let mut msg = device.to_owned();
        msg.push(format!(": {e}"));
        msg
    })?;
    let read = || rtc_read(file.as_fd()).map_err(|e| e.to_string());
    let sample = |wait: bool| -> Result<_, OsString> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut t = read()?;
        if wait {
            // RTC_RD_TIME is the only read interface. Bound the wait for
            // a tick and discard a sample spanning a scheduling delay.
            loop {
                let start = Instant::now();
                if start >= deadline {
                    return Err("hardware clock tick timed out".into());
                }
                let previous = t[0];
                std::thread::sleep(Duration::from_millis(1));
                t = read()?;
                if t[0] != previous && start.elapsed() < Duration::from_millis(10) {
                    break;
                }
            }
        }
        let at = Instant::now();
        Ok((decode(scale, t, initial)?, at))
    };
    let (target, anchor) = if matches!(action, "set" | "systohc") {
        let t = date.unwrap_or(initial);
        if update {
            let (rtc, at) = sample(true)?;
            // Compare both clocks at the tick, including time spent waiting
            // since the supplied date or initial system time.
            let elapsed = at.duration_since(start) + Duration::from_nanos(t.nanoseconds().into());
            let reference = Timestamp::new(
                t.seconds() + elapsed.as_secs() as i64,
                elapsed.subsec_nanos(),
            )
            .map_err(|_| "date out of range")?;
            adj.set(reference, Some(rtc))?;
        } else {
            adj.set(t, None)?;
        }
        (t, start)
    } else {
        let (raw, at) = sample(action == "adjust" || (action == "hctosys" && !dry))?;
        let corrected = if action == "show" {
            raw
        } else {
            adj.apply(raw, false)?
        };
        match action {
            "hctosys" => {
                if dry {
                    out.line(format_args!(
                        "hwclock: would set system clock to {}",
                        display(corrected)?
                    ));
                } else {
                    // CLOCK_REALTIME, clock_settime(2).
                    bu_sys::set_clock_time(
                        0,
                        &bu_sys::Timespec {
                            tv_sec: corrected.seconds(),
                            tv_nsec: corrected.nanoseconds().into(),
                        },
                    )
                    .map_err(clock_settime_error)?
                }
                return Ok(());
            }
            "adjust" => {
                if adj.correction(raw).abs() < 1. {
                    if has("localtime") || has("utc") {
                        if let Some(path) = path {
                            // A scale declaration does not settle pending drift.
                            adj.save(path, None, dry, out)?;
                        }
                    }
                    if verbose {
                        out.line(format_args!("hwclock: no adjustment needed"))
                    }
                    if dry {
                        out.line(format_args!("hwclock: would leave RTC unchanged"));
                    }
                    return Ok(());
                }
                (corrected, at)
            }
            _ => {
                out.line(format_args!("{}", display(corrected)?));
                return Ok(());
            }
        }
    };
    // rtc_ioctl accepts only years 2000 through 2099. Validate dry runs too.
    calendar(scale, target)?;
    if dry {
        out.line(format_args!(
            "hwclock: would set RTC to {}",
            scale.format(target, "%F %T").map_err(|_| "invalid date")?
        ));
    }
    // hwclock(8) --delay is the phase after the whole second at which
    // to set the RTC. Use the existing one-tick wait, without retries.
    let phase = Duration::from_secs_f64(delay);
    let fraction = Duration::from_nanos(target.nanoseconds().into());
    let elapsed = fraction + anchor.elapsed();
    let tick = elapsed.saturating_sub(phase).as_secs() + u64::from(elapsed >= phase);
    let due = Duration::from_secs(tick) + phase;
    let target =
        Timestamp::new(target.seconds() + tick as i64, 0).map_err(|_| "date out of range")?;
    let value = calendar(scale, target)?;
    if !dry {
        std::thread::sleep(due.saturating_sub(fraction + anchor.elapsed()));
        rtc_set(file.as_fd(), &value).map_err(|e| e.to_string())?;
    }
    if let Some(path) = path {
        adj.save(path, Some(target), dry, out)?
    }
    Ok(())
}
fn clock_settime_error(e: std::io::Error) -> String {
    format!("clock_settime: Os({})", bu_sys::errno_name(&e))
}

#[test]
fn clock_settime_diagnostic() {
    let denied = std::io::Error::from_raw_os_error(1);
    assert_eq!(clock_settime_error(denied), "clock_settime: Os(EPERM)");
}

fn decode(scale: &Zone, t: RtcTime, stamp: Timestamp) -> Result<Timestamp, OsString> {
    let date = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        i64::from(t[5]) + 1900,
        i64::from(t[4]) + 1,
        t[3],
        t[2],
        t[1],
        t[0]
    );
    scale
        .parse(&date, stamp)
        .map_err(|_| "invalid hardware time".into())
}
// rtc(4) uses struct tm's month and year origins (localtime(3)).
fn calendar(scale: &Zone, stamp: Timestamp) -> Result<RtcTime, OsString> {
    let text = scale
        .format(stamp, "%S %M %H %d %m %Y %w %j")
        .map_err(|_| "time out of range")?;
    let mut t = [0; 9];
    for (v, part) in t.iter_mut().zip(text.split_whitespace()) {
        *v = part.parse().map_err(|_| "invalid date field")?
    }
    if !(2000..=2099).contains(&t[5]) {
        return Err("--date outside RTC range".into());
    }
    t[4] -= 1;
    t[5] -= 1900;
    t[7] -= 1;
    Ok(t)
}
