//! hwclock(8)
use bu_opt::{Arg::*, Spec};
use bu_sys::process::{rtc_read, rtc_set, RtcTime};
use bu_time::{Timestamp, Zone};
use std::{ffi::OsString, io::Write};
use std::{
    fs::File,
    os::fd::AsFd,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
fn main() -> std::process::ExitCode {
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(&mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"hwclock: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    };
    out.finish(&bu_diag::Diagnostics(env!("CARGO_PKG_NAME")), status)
}
fn run(out: &mut bu_diag::Reports) -> Result<(), OsString> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("show", Some('r'), Flag),
            Spec::new("hctosys", Some('s'), Flag),
            Spec::new("systohc", Some('w'), Flag),
            Spec::new("utc", Some('u'), Flag),
            Spec::new("rtc", Some('f'), Required),
            Spec::new("test", None, Flag),
            Spec::new("noadjfile", None, Flag),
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
                out.line(format_args!("Usage: hwclock [-r | -s | -w] [-u] [-f DEVICE] [--test]\nRead the UTC clock, copy it to system time, or copy system time to it.\n--test computes the transfer without setting a clock."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!("hwclock {}", env!("CARGO_PKG_VERSION")));
                return Ok(());
            }
            _ => {}
        }
    }
    let mut action = None;
    let mut device = std::ffi::OsStr::new("/dev/rtc0");
    let mut dry = false;
    if !parsed.operands.is_empty() {
        return Err("unexpected argument".into());
    }
    for opt in parsed.options {
        match opt.name {
            "show" | "hctosys" | "systohc" => {
                if action.replace(opt.name).is_some() {
                    return Err("mutually exclusive arguments: --adjust --show --hctosys --systohc --get --predict --set --systz".into());
                }
            }
            "rtc" => device = opt.value.unwrap(),
            "test" => dry = true,
            _ => (),
        }
    }
    let file = File::open(device).map_err(|e| {
        let mut msg = device.to_owned();
        msg.push(format!(": {e}"));
        msg
    })?;
    // RTC_SET_TIME carries whole seconds only. Resample after sleeping
    // so crossing a minute or waking late cannot write a stale calendar.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    if action == Some("systohc") {
        loop {
            std::thread::sleep(Duration::from_nanos(1_000_000_000 - u64::from(now.subsec_nanos())));
            now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?;
            if now.subsec_millis() < 10 {
                break;
            }
            if Instant::now() >= deadline {
                return Err("missed system clock tick".into());
            }
        }
    }
    let stamp = Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
        .map_err(|_| "system time out of range")?;
    let utc = Zone::utc();
    if action == Some("systohc") {
        let t = calendar(stamp)?;
        if !dry {
            rtc_set(file.as_fd(), &t).map_err(|e| e.to_string())?
        }
    } else {
        let read = || rtc_read(file.as_fd()).map_err(|e| e.to_string());
        let mut t = read()?;
        if action == Some("hctosys") {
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
        let date = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            i64::from(t[5]) + 1900,
            i64::from(t[4]) + 1,
            t[3],
            t[2],
            t[1],
            t[0]
        );
        let rtc = utc
            .parse(&date, stamp)
            .map_err(|_| "invalid hardware time")?;
        if action == Some("hctosys") {
            // libc crate CLOCK_REALTIME, clock_settime(2).
            if !dry {
                bu_sys::clock_settime(
                    0,
                    &bu_sys::Timespec {
                        tv_sec: rtc.seconds(),
                        tv_nsec: 0,
                    },
                )
                .map_err(|e| format!("clock_settime: {e:?}"))?
            }
        } else {
            let local = Zone::load(std::env::var("TZ").ok().as_deref())
                .and_then(|zone| zone.format(rtc, "%F %T.000000%:z"))
                .map_err(|_| "cannot format local time")?;
            out.line(format_args!("{local}"))
        }
    }
    Ok(())
}
// rtc(4) uses struct tm's month and year origins (localtime(3)).
fn calendar(stamp: Timestamp) -> Result<RtcTime, OsString> {
    let text = Zone::utc()
        .format(stamp, "%S %M %H %d %m %Y %w %j")
        .map_err(|_| "time out of range")?;
    let mut t = [0; 9];
    for (v, part) in t.iter_mut().zip(text.split_whitespace()) {
        *v = part.parse().map_err(|_| "invalid date field")?
    }
    t[4] -= 1;
    t[5] -= 1900;
    t[7] -= 1;
    Ok(t)
}
