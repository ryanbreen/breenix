#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_utmp::{self as db, cli::number, column, LastLogin};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

fn matches_user(key: &[u8], name: &[u8], uid: u32) -> bool {
    if key == name {
        return true;
    }
    let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u32>().ok();
    if let Some(i) = key.iter().position(|&b| b == b'-') {
        let (lo, hi) = (&key[..i], &key[i + 1..]);
        (lo.is_empty() || number(lo).is_some_and(|n| n <= uid))
            && (hi.is_empty() || number(hi).is_some_and(|n| n >= uid))
    } else {
        number(key) == Some(uid)
    }
}
const HELP: &str = "[OPTION]...
Report each account's latest login.
  -u, --user LOGIN|RANGE   Select a name, UID, or inclusive UID range
  -b, --before DAYS        Select older logins
  -t, --time DAYS          Select recent logins
  -R, --root DIR           Read account and log files below DIR";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    db::cli::command(
        "lastlog",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::new("before", Some('b'), Required),
            Spec::new("time", Some('t'), Required),
            Spec::new("user", Some('u'), Required),
            Spec::new("root", Some('R'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", None, Flag),
        ],
        HELP,
        |p| {
            if !p.operands.is_empty() {
                return Err(db::cli::extra());
            }
            let get = |key| {
                p.options
                    .iter()
                    .rev()
                    .find(|o| o.name == key)
                    .and_then(|o| o.value)
            };
            let root = get("root").map(Path::new).unwrap_or(Path::new("/"));
            let now = db::now();
            let cutoff = |key| -> io::Result<Option<i64>> {
                get(key)
                    .map(|s| {
                        number::<u32>(s)
                            .map(|n| now - i64::from(n) * 86400)
                            .map_err(|_| {
                                db::cli::fail(
                                    [b"invalid numeric argument '".as_slice(), s.as_bytes(), b"'"]
                                        .concat(),
                                )
                            })
                    })
                    .transpose()
            };
            let before = cutoff("before")?;
            let recent = cutoff("time")?;
            let key = get("user");
            let accounts = fs::read(root.join("etc/passwd"))?;
            let mut file = match File::open(root.join("var/log/lastlog")) {
                Ok(f) => Some(f),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let zone = db::zone();
            let mut out = io::stdout().lock();
            let mut header = false;
            let mut found = false;
            for line in accounts.split(|&b| b == b'\n') {
                let mut fields = line.split(|&b| b == b':');
                let Some(name) = fields.next() else { continue };
                let Some(uid) = fields
                    .nth(1)
                    .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u32>().ok())
                else {
                    continue;
                };
                if key.is_some_and(|s| !matches_user(s.as_bytes(), name, uid)) {
                    continue;
                }
                found = true;
                let r = match file.as_mut() {
                    Some(f) => LastLogin::load(f, uid)?,
                    None => LastLogin::default(),
                };
                if before.is_some_and(|v| r.seconds > v) || recent.is_some_and(|v| r.seconds < v) {
                    continue;
                }
                if !header {
                    writeln!(out,"Username         Port     From                                       Latest")?;
                    header = true;
                }
                let mut buf = Vec::new();
                column(&mut buf, name, 16);
                buf.push(b' ');
                column(&mut buf, &r.line, 8);
                buf.push(b' ');
                column(&mut buf, &r.host, 41);
                buf.push(b' ');
                let time = if r.seconds == 0 {
                    "**Never logged in**".into()
                } else {
                    db::date(&zone, r.seconds, "%a %b %e %T %z %Y")
                };
                writeln!(buf, "{time}")?;
                out.write_all(&buf)?;
            }
            if let Some(key) = key.filter(|_| !found) {
                return Err(db::cli::fail(
                    [b"Unknown user or range: ".as_slice(), key.as_bytes()].concat(),
                ));
            }
            Ok(())
        },
    )
}
