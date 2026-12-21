//! crond
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("foreground", Some('f'), Arg::Flag),
    Spec::new("loglevel", Some('L'), Arg::Required),
    Spec::new("spool", Some('c'), Arg::Required),
    Spec::new("once", None, Arg::Flag),
    Spec::new("dispatch", None, Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: crond [-f] [-L MASK] [-c DIR] [--once]\nRun personal schedules. -f keeps the daemon attached. Add log bits 1 for start, 2 for end, 4 for failure, and 8 for PID.\n-c DIR reads DIR/crontab as the invoking account. --once runs its startup jobs and exits.";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
const CRON_HELP:&str="Usage: cron [-n|-f] [-iP] [--spool DIR --once]\nRun personal schedules. -n and -f stay attached, -i selects polling, and -P inherits PATH.";
const CRON: &[Spec] = &[
    Spec::new("foreground", Some('n'), Arg::Flag),
    Spec::short_only("foreground", 'f'),
    Spec::short_only("poll", 'i'),
    Spec::new("spool", None, Arg::Required),
    Spec::new("once", None, Arg::Flag),
    Spec::new("dispatch", None, Arg::Required),
    Spec::new("loglevel", Some('L'), Arg::Required),
    Spec::short_only("path", 'P'),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    command("crond", env!("CARGO_PKG_VERSION"), argv)
}
pub fn cron(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    command("cron", version, argv)
}
fn command(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(if name == "cron" { CRON } else { OPTIONS }, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = write!(out, "{name}: ");
            let _ = out.write_all(e.as_bytes());
            // The reference follows the diagnostic with its usage.
            let _ = writeln!(out, "\n{}", if name == "cron" { CRON_HELP } else { HELP });

            return ExitCode::from(1);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => {
                return bu_sys::finish(
                    name,
                    writeln!(
                        io::stdout(),
                        "{}",
                        if name == "cron" { CRON_HELP } else { HELP }
                    ),
                )
            }
            "version" => return bu_sys::finish(name, bu_diag::print_version(name, version)),
            _ => (),
        }
    }
    match run(parsed, &args, name) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{name}: {e}");
            ExitCode::from(1)
        }
    }
}

use bu_cron::{spool, Job};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn log(message: &[u8]) {
    if bu_syslog::local(78, b"CRON", message).is_err() {
        let _ = io::stderr().write_all(message);
        let _ = writeln!(io::stderr());
    }
}
fn send_output(output: io::PipeReader, recipient: &OsStr) -> io::Result<()> {
    use io::{BufRead, BufReader};
    let mut reader = BufReader::new(output);
    if reader.fill_buf()?.is_empty() {
        return Ok(());
    }
    let delivery = (|| {
        let mut sender = Command::new("/usr/sbin/sendmail")
            .env_clear()
            .arg("--")
            .arg(recipient)
            .stdin(Stdio::piped())
            .spawn()?;
        let mut msg = sender.stdin.take().unwrap();
        let written = msg
            .write_all(b"Subject: Cron job output\n\n")
            .and_then(|_| io::copy(&mut reader, &mut msg));
        drop(msg);
        let status = sender.wait()?;
        written?;
        if !status.success() {
            return Err(bad("mail delivery failed"));
        }
        Ok(())
    })();
    // A missing or short-reading mailer must not break the job's pipe.
    if delivery.is_err() {
        io::copy(&mut reader, &mut io::sink())?;
    }
    delivery
}
fn execute(job: Job, level: u8, scratch: bool, inherit: bool) -> io::Result<bool> {
    let user = bu_sys::identity::session::account_by_uid(Path::new("/"), bu_sys::user_ids().0);
    let var = |name: &[u8]| job.env.get(name).map(|x| OsStr::from_bytes(x));
    let shell = var(b"SHELL").unwrap_or(OsStr::new("/bin/sh"));
    let mut c = Command::new(shell);
    c.env_clear().env("SHELL", shell).env(
        "PATH",
        if inherit {
            std::env::var_os("PATH").unwrap_or_default()
        } else {
            OsString::from("/usr/bin:/bin")
        },
    );
    for (key, value) in &job.env {
        c.env(OsStr::from_bytes(key), OsStr::from_bytes(value));
    }
    let mut recipient = OsString::new();
    if let Some(a) = user {
        let home = OsStr::new(&a.home);
        let home = var(b"HOME").unwrap_or(home);
        recipient = OsStr::new(&a.name).to_owned();
        c.env("HOME", home)
            .env("LOGNAME", &recipient)
            .env("USER", &recipient);
        if !scratch {
            c.current_dir(home);
        }
    } else if !scratch {
        return Err(spool::denied());
    }
    if let Some(mail) = var(b"MAILTO") {
        recipient = mail.to_owned()
    }
    let output = if !scratch && !recipient.is_empty() {
        let (read, write) = io::pipe()?;
        c.stdout(write.try_clone()?).stderr(write);
        Some(read)
    } else {
        if !scratch {
            c.stdout(Stdio::null()).stderr(Stdio::null());
        }
        None
    };
    let mut child = c
        .arg("-c")
        .arg(OsStr::from_bytes(&job.command))
        .stdin(Stdio::piped())
        .spawn()?;
    drop(c); // Release both parent copies of the output writer before reading.
    let id = child.id();
    let label = if level & 8 != 0 {
        format!("[{id}] ")
    } else {
        String::new()
    };
    if level & 1 != 0 {
        log(&[label.as_bytes(), b"START ", &job.command].concat())
    }
    let mut pipe = child.stdin.take().unwrap();
    let (status, delivery) = std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let result = pipe.write_all(&job.input);
            drop(pipe);
            result
        });
        let delivery = output.map(|r| send_output(r, &recipient)).transpose();
        let result = child.wait();
        if let Err(e) = writer.join().unwrap() {
            if e.kind() != io::ErrorKind::BrokenPipe {
                return Err(e);
            }
        }
        result.map(|status| (status, delivery))
    })?;
    let success = status.success();
    if level & 2 != 0 || (!success && level & 4 != 0) {
        log(&[
            label.as_bytes(),
            format!("END {status} ").as_bytes(),
            &job.command,
        ]
        .concat())
    }
    delivery?;
    Ok(success)
}
fn jobs(
    data: &[u8],
    times: &[i64],
    level: u8,
    scratch: bool,
    wait: bool,
    inherit: bool,
) -> io::Result<u8> {
    let mut tasks = Vec::new();
    let mut failed = false;
    for job in bu_cron::parse(data)? {
        if !job.scheduled(times)? {
            continue;
        }
        match std::thread::Builder::new().spawn(move || {
            match execute(job, level, scratch, inherit) {
                Ok(success) => success,
                Err(e) => {
                    log(e.to_string().as_bytes());
                    false
                }
            }
        }) {
            Ok(handle) => tasks.push(handle),
            Err(e) => {
                failed = true;
                log(e.to_string().as_bytes())
            }
        }
    }
    if wait {
        for task in tasks {
            failed |= !task.join().unwrap_or(false)
        }
    }
    Ok(u8::from(failed))
}
fn dispatch(name: &OsStr, times: &[i64], level: u8, inherit: bool) -> io::Result<u8> {
    use bu_sys::process::{setgroups, setresgid, setresuid};
    if bu_sys::user_ids() != (0, 0) {
        return Err(spool::denied());
    }
    spool::directory(Path::new(spool::ROOT), 0)?;
    let (path, uid) = spool::account(Some(name), 0)?;
    let data = spool::read(&path, 0)?;
    let user =
        bu_sys::identity::session::account_by_uid(Path::new("/"), uid).ok_or_else(spool::denied)?;
    if OsStr::new(&user.name) != name {
        return Err(spool::denied());
    }
    setgroups(&user.groups)?;
    setresgid(user.gid, user.gid, user.gid)?;
    setresuid(uid, uid, uid)?;
    if bu_sys::user_ids() != (uid, uid) {
        return Err(spool::denied());
    }
    jobs(&data, times, level, false, true, inherit)
}
fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}
fn run(p: Parsed<'_>, args: &[OsString], program: &str) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    let level = value("loglevel")
        .unwrap_or(OsStr::new("1"))
        .to_str()
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|x| *x <= 15)
        .ok_or_else(|| bad("invalid log level"))?;
    if let Some(name) = value("dispatch") {
        let times = p
            .operands
            .iter()
            .map(|s| {
                s.to_str()
                    .and_then(|t| t.parse().ok())
                    .ok_or_else(|| bad("invalid minute"))
            })
            .collect::<io::Result<Vec<i64>>>()?;
        return dispatch(name, &times, level, has("path"));
    }
    let scratch = value("spool").map(Path::new);
    if !p.operands.is_empty() || has("once") && scratch.is_none() {
        return Err(bad("expected a private spool"));
    }
    if !has("foreground") && !has("once") {
        detach(args, program)?;
        return Ok(0);
    }
    let mut children = Vec::<Child>::new();
    let mut times = Vec::<i64>::new();
    loop {
        if let Some(dir) = scratch {
            let uid = bu_sys::user_ids().0;
            spool::directory(dir, uid)?;
            let status = jobs(
                &spool::read(&dir.join("crontab"), uid)?,
                &times,
                level,
                true,
                has("once"),
                has("path"),
            )?;
            if has("once") {
                return Ok(status);
            }
        } else {
            spool::directory(Path::new(spool::ROOT), 0)?;
            children.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
            for item in fs::read_dir(spool::ROOT)? {
                let name = item?.file_name();
                if !bu_sys::identity::parse::valid_name(name.as_bytes()) {
                    continue;
                }
                // One worker per account drops all credentials before parsing the
                // user's calendar, environment, timezone, or shell command.
                use std::os::unix::process::CommandExt;
                let mut worker = Command::new(std::env::current_exe()?);
                worker
                    .arg0(program)
                    .env_clear()
                    .arg("-L")
                    .arg(level.to_string())
                    .arg("--dispatch")
                    .arg(name);
                if has("path") {
                    worker
                        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                        .arg("-P");
                }
                worker.args(times.iter().map(i64::to_string));
                match worker.spawn() {
                    Ok(child) => children.push(child),
                    Err(e) => log(e.to_string().as_bytes()),
                }
            }
        }
        let start = now()?;
        if times.is_empty() {
            times.push(start as i64);
        }
        bu_sys::screen::poll_input(None, Duration::from_secs(60 - start % 60))?;
        if times.len() == 181 {
            times.remove(0);
        }
        times.push(now()? as i64);
    }
}
fn detach(args: &[OsString], program: &str) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut c = Command::new(std::env::current_exe()?);
    c.arg0(program)
        .arg("-f")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut c, false);
    c.spawn().map(|_| ())
}
