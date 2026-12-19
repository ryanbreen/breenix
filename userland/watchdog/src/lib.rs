//! watchdog(8) device feeder and watchdog.conf(5) timing settings.
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};
#[cfg(test)]
mod tests;
const HELP:&str="Usage: watchdog [-Fq] [-c FILE] [-t INTERVAL] [-T TIMEOUT] [-X COUNT]\nFeed /dev/watchdog, using seconds for both timers. -F stays in the foreground.\n-c selects the configuration file, -q leaves the device alone, and -X limits feeds.";
const OPTIONS: &[Spec] = &[
    Spec::new("foreground", Some('F'), Flag),
    Spec::new("no-action", Some('q'), Flag),
    Spec::new("config-file", Some('c'), Required),
    Spec::new("interval", Some('t'), Required),
    Spec::new("watchdog-timeout", Some('T'), Required),
    Spec::new("loop-exit", Some('X'), Required),
    Spec::new("help", None, Flag),
];
struct Settings {
    device: OsString,
    interval: i32,
    timeout: i32,
    loops: Option<i32>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            device: "/dev/watchdog".into(),
            interval: 1,
            timeout: 60,
            loops: None,
        }
    }
}
fn seconds(bytes: &[u8]) -> io::Result<i32> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .ok_or(io::Error::other("expected a positive integer"))
}
impl Settings {
    fn configure(&mut self, data: &[u8]) -> io::Result<()> {
        for (index, line) in data.split(|&b| b == b'\n').enumerate() {
            let line = line.split(|&b| b == b'#').next().unwrap().trim_ascii();
            if line.is_empty() {
                continue;
            }
            let Some(eq) = line.iter().position(|&b| b == b'=') else {
                return Err(io::Error::other("expected setting = value"));
            };
            let value = line[eq + 1..].trim_ascii();
            let key = line[..eq].trim_ascii();
            if key.is_empty() || value.is_empty() {
                return Err(io::Error::other("expected setting = value"));
            }
            match key {
                b"watchdog-device" => self.device = OsStr::from_bytes(value).to_owned(),
                b"watchdog-timeout" => self.timeout = seconds(value)?,
                b"interval" => self.interval = seconds(value)?,
                _ => eprintln!(
                    "watchdog: line {}: ignoring unsupported setting {:?}",
                    index + 1,
                    OsStr::from_bytes(key)
                ),
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Set(i32),
    Feed,
    Close,
}
fn drive(
    opts: &Settings,
    mut issue: impl FnMut(Event) -> io::Result<i32>,
    mut stopped: impl FnMut(Duration) -> io::Result<bool>,
) -> io::Result<()> {
    let result = (|| {
        let actual = issue(Event::Set(opts.timeout))?;
        if actual <= opts.interval {
            return Err(io::Error::other("device timeout too short for interval"));
        }
        let mut remaining = opts.loops;
        loop {
            issue(Event::Feed)?;
            if let Some(n) = &mut remaining {
                *n -= 1;
                if *n == 0 {
                    break;
                }
            }
            if stopped(Duration::from_secs(opts.interval as u64))? {
                break;
            }
        }
        Ok(())
    })();
    // Opening arms the counter. Even a refused SETTIMEOUT needs a magic close.
    result.and(issue(Event::Close).map(|_| ()))
}
fn device(file: &mut File, event: Event) -> io::Result<i32> {
    use std::os::fd::AsRawFd;
    let mut seconds = 0i32;
    let request: u64 = match event {
        Event::Set(n) => {
            seconds = n;
            0xc0045706
        }
        Event::Feed => 0x80045705,
        Event::Close => return file.write_all(b"V").map(|_| 0),
    };
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::syscall::{nr, raw};
        // SAFETY: the descriptor is live, and both watchdog requests take
        // at most one writable int, retained until the syscall returns.
        let rc = unsafe {
            raw::syscall3(
                nr::IOCTL,
                file.as_raw_fd() as u64,
                request,
                &mut seconds as *mut i32 as u64,
            )
        } as i64;
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc as i32));
        }
    }
    #[cfg(not(target_os = "breenix"))]
    {
        extern "C" {
            fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        }
        // SAFETY: the Linux watchdog API takes an int pointer. The file
        // and the pointed-to integer are live throughout the synchronous call.
        if unsafe { ioctl(file.as_raw_fd(), request as _, &mut seconds as *mut i32) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(seconds)
}
fn run(args: bu_opt::Parsed<'_>, mut opts: Settings) -> io::Result<()> {
    use bu_sys::{
        launch,
        shell::{fork, Fork},
        signal::*,
    };
    if !args.operands.is_empty() {
        return Err(io::Error::other("unexpected operand"));
    }
    let (mut foreground, mut disabled) = (false, false);
    for option in args.options {
        let value = option.value.unwrap_or_default().as_bytes();
        match option.name {
            "interval" => opts.interval = seconds(value)?,
            "watchdog-timeout" => opts.timeout = seconds(value)?,
            "loop-exit" => opts.loops = Some(seconds(value)?),
            "foreground" => foreground = true,
            "no-action" => disabled = true,
            _ => (),
        }
    }
    if opts.interval >= opts.timeout {
        return Err(io::Error::other("interval must be shorter than timeout"));
    }
    let mask = sigmask(SIGTERM) | sigmask(SIGINT) | sigmask(SIGHUP);
    sigprocmask(SIG_BLOCK, Some(&mask), None)?;
    let mut file = if disabled {
        None
    } else {
        // Reject ordinary files before arming to avoid writing a magic-close byte.
        use std::os::unix::fs::FileTypeExt;
        if !std::fs::metadata(&opts.device)?
            .file_type()
            .is_char_device()
        {
            return Err(io::Error::other("expected a watchdog character device"));
        }
        Some(File::options().write(true).open(&opts.device)?)
    };
    if !foreground {
        let detach = (|| {
            if let Fork::Parent(_) = fork()? {
                return Ok(true);
            }
            bu_sys::process::setsid()?;
            let null = File::options().read(true).write(true).open("/dev/null")?;
            for fd in 0..3 {
                launch::redirect(&null, fd)?
            }
            Ok(false)
        })();
        match detach {
            Ok(true) => return Ok(()),
            Err(e) => {
                if let Some(f) = file.as_mut() {
                    device(f, Event::Close)?;
                }
                return Err(e);
            }
            Ok(false) => (),
        }
    }
    drive(
        &opts,
        |event| match file.as_mut() {
            Some(f) => device(f, event),
            None => Ok(opts.timeout),
        },
        |delay| launch::wait_signal(mask, Some(delay)).map(|s| s.is_some()),
    )
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(text) => {
            let _ = io::stderr()
                .write_all(&[b"watchdog: ".as_slice(), text.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    if parsed.options.iter().any(|o| o.name == "help") {
        return bu_sys::finish("watchdog", writeln!(io::stdout(), "{HELP}"));
    }
    let config = parsed
        .options
        .iter()
        .rev()
        .find(|o| o.name == "config-file")
        .and_then(|o| o.value);
    let path = config.unwrap_or(OsStr::new("/etc/watchdog.conf"));
    let mut opts = Settings::default();
    match File::open(path) {
        Ok(file) => {
            let mut data = Vec::new();
            if let Err(e) = file.take(65537).read_to_end(&mut data).and_then(|_| {
                if data.len() > 65536 {
                    Err(io::Error::other("configuration exceeds 64 KiB"))
                } else {
                    opts.configure(&data)
                }
            }) {
                return bu_sys::finish("watchdog", Err(e));
            }
        }
        Err(e) if config.is_none() && e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => {
            let reason = if e.kind() == io::ErrorKind::NotFound {
                "No such file or directory".to_owned()
            } else {
                e.to_string()
            };
            let _ = io::stderr().write_all(
                &[
                    b"watchdog: Can't open config file \"".as_slice(),
                    path.as_bytes(),
                    b"\" (",
                    reason.as_bytes(),
                    b")\n",
                ]
                .concat(),
            );
            return ExitCode::from(2);
        }
    }
    bu_sys::finish("watchdog", run(parsed, opts))
}
