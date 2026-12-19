//! syslogd
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("no-detach", Some('n'), Arg::Flag),
    Spec::new("rcfile", Some('f'), Arg::Required),
    Spec::new("inet", Some('r'), Arg::Flag),
    Spec::new("socket", Some('p'), Arg::Required),
    Spec::new("bind-port", Some('B'), Arg::Required),
    Spec::new("bind", Some('b'), Arg::Required),
    Spec::new("sync", Some('S'), Arg::Flag),
    Spec::new("input", None, Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: syslogd [-nSr] [-f FILE] [-p SOCKET] [-b ADDRESS] [-B PORT]\nRoute local datagrams using syslog.conf. Use -n for the foreground, -S to sync files, and -r to accept UDP.\n--input - sends each stdin line through the local socket and exits at EOF.";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = out.write_all(b"syslogd: ");
            let _ = out.write_all(e.as_bytes());
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "Try 'syslogd --help' or 'syslogd --usage' for more information."
            );
            return ExitCode::from(64);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("syslogd", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "syslogd",
                    writeln!(io::stdout(), "syslogd {}", env!("CARGO_PKG_VERSION")),
                )
            }
            _ => (),
        }
    }
    match run(parsed) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let _ = writeln!(io::stderr(), "syslogd: {e}");
            ExitCode::from(64)
        }
    }
}

use bu_sys::signal::{sigaction, Sigaction, SIGHUP};
use std::{
    fs::{self, OpenOptions},
    io::BufRead,
    net::{Ipv4Addr, UdpSocket},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        net::UnixDatagram,
    },
    path::Path,
};
fn config(file: Option<&OsStr>) -> io::Result<Vec<bu_syslog::Rule>> {
    match fs::read(file.unwrap_or(OsStr::new("/etc/syslog.conf"))) {
        Ok(text) => bu_syslog::rules(&text),
        Err(e) if file.is_none() && e.kind() == io::ErrorKind::NotFound => {
            bu_syslog::rules(b"*.* /var/log/messages")
        }
        Err(e) => Err(e),
    }
}
fn deliver(action: &[u8], wire: &[u8], record: &[u8], remote: bool, sync: bool) -> io::Result<()> {
    if action == b"-" {
        return io::stdout().write_all(record);
    }
    if let Some(name) = action.strip_prefix(b"@") {
        if !remote {
            UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?.send_to(
                wire,
                (
                    std::str::from_utf8(name).map_err(|_| bad("invalid destination"))?,
                    514,
                ),
            )?;
        }
        return Ok(());
    }
    if action.starts_with(b"/") || action.starts_with(b"-/") {
        let file = action.strip_prefix(b"-").unwrap_or(action);
        let mut out = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(OsStr::from_bytes(file))?;
        out.write_all(record)?;
        if sync && !action.starts_with(b"-") {
            out.sync_data()?
        }
        return Ok(());
    }
    for login in bu_utmp::current(None)? {
        if login.active()
            && (action == b"*" || action.split(|&c| c == b',').any(|u| u == login.user))
            && login.tty().is_some_and(|m| m.file_type().is_char_device())
        {
            let path = Path::new("/dev").join(OsStr::from_bytes(&login.line));
            if let Ok(mut out) = OpenOptions::new()
                .write(true)
                .custom_flags((bu_sys::OpenFlags::NONBLOCK | bu_sys::OpenFlags::NOFOLLOW) as i32)
                .open(path)
            {
                let _ = out.write_all(record);
            }
        }
    }
    Ok(())
}
fn route(rules: &[bu_syslog::Rule], wire: &[u8], remote: bool, sync: bool) -> io::Result<()> {
    let (pri, msg) = bu_syslog::decode(wire);
    let mut record = msg
        .strip_suffix(b"\0")
        .unwrap_or(msg)
        .strip_suffix(b"\n")
        .unwrap_or_else(|| msg.strip_suffix(b"\0").unwrap_or(msg))
        .to_vec();
    for c in &mut record {
        if matches!(*c, b'\n' | b'\r' | 0) {
            *c = b' '
        }
    }
    record.push(b'\n');
    let mut result = Ok(());
    for rule in rules.iter().filter(|r| r.matches(pri)) {
        if let Err(e) = deliver(&rule.action, wire, &record, remote, sync) {
            result = Err(e)
        }
    }
    result
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |s| p.options.iter().any(|o| o.name == s);
    let value = |s| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == s)
            .and_then(|o| o.value)
    };
    let file = value("rcfile");
    let mut rules = config(file)?;
    let path = Path::new(value("socket").unwrap_or(OsStr::new(bu_syslog::SOCKET)));
    let sync = has("sync");
    if !p.operands.is_empty() || value("input").is_some_and(|v| v != "-") {
        return Err(bad("unexpected input"));
    }
    if !has("no-detach") && !has("input") {
        detach()?;
        return Ok(0);
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        let test = UnixDatagram::unbound()?;
        if test
            .connect(path)
            .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
        {
            fs::remove_file(path)?
        }
    }
    let local = UnixDatagram::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
    let mut buf = [0; 65536];
    if has("input") {
        for row in io::stdin().lock().split(b'\n') {
            bu_syslog::send(path, &row?)?;
            let n = local.recv(&mut buf)?;
            route(&rules, &buf[..n], false, sync)?;
        }
        fs::remove_file(path)?;
        return Ok(0);
    }
    let mut hup = Sigaction::counted();
    hup.flags = bu_sys::signal::SA_RESTART;
    sigaction(SIGHUP, Some(&hup), None)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(64);
    if has("inet") {
        let port = value("bind-port")
            .unwrap_or(OsStr::new("514"))
            .to_str()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| bad("bad port"))?;
        let udp = match value("bind") {
            Some(addr) => {
                UdpSocket::bind((addr.to_str().ok_or_else(|| bad("bad address"))?, port))?
            }
            None => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?,
        };
        let remote = tx.clone();
        std::thread::spawn(move || {
            let mut data = [0; 65536];
            while let Ok(n) = udp.recv(&mut data) {
                if remote.send((true, data[..n].to_vec())).is_err() {
                    break;
                }
            }
        });
    }
    std::thread::spawn(move || {
        while let Ok(n) = local.recv(&mut buf) {
            if tx.send((false, buf[..n].to_vec())).is_err() {
                break;
            }
        }
    });
    let mut generation = 0;
    for (remote, msg) in rx {
        let current = bu_sys::handlers::caught(SIGHUP);
        if generation != current {
            generation = current;
            match config(file) {
                Ok(new) => rules = new,
                Err(e) => eprintln!("syslogd: {e}"),
            }
        }
        if let Err(e) = route(&rules, &msg, remote, sync) {
            eprintln!("syslogd: {e}")
        }
    }
    Err(bad("listener closed"))
}
fn detach() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut c = Command::new(std::env::current_exe()?);
    c.arg0("syslogd")
        .arg("-n")
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut c, false);
    c.spawn().map(|_| ())
}
