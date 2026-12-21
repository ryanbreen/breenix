#![forbid(unsafe_code)]
use bu_opt::{Arg::Flag, Parsed, Spec};
use bu_utmp::{self as db, column};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    process::ExitCode,
};
struct Person {
    name: Vec<u8>,
    home: OsString,
    shell: OsString,
}
fn person(login: &[u8]) -> Option<Person> {
    #[cfg(not(target_os = "breenix"))]
    let (gecos, home, shell) = {
        let a = bu_sys::identity::user_by_name(login)?;
        (
            a.gecos.as_bytes().to_vec(),
            a.home,
            a.shell.into_os_string(),
        )
    };
    #[cfg(target_os = "breenix")]
    let (gecos, home, shell) = {
        let data = std::fs::read("/etc/passwd").ok()?;
        let p = data
            .split(|&b| b == b'\n')
            .filter_map(bu_sys::identity::parse::Passwd::parse)
            .find(|p| p.fields[0] == login)?;
        (
            p.fields[4].to_vec(),
            std::ffi::OsStr::from_bytes(p.fields[5]).to_owned(),
            std::ffi::OsStr::from_bytes(p.fields[6]).to_owned(),
        )
    };
    let mut capital = login.to_vec();
    if let Some(c) = capital.first_mut() {
        c.make_ascii_uppercase();
    }
    let mut name = Vec::new();
    for &c in gecos.iter().take_while(|&&c| c != b',') {
        if c == b'&' {
            name.extend(&capital)
        } else {
            name.push(c)
        }
    }
    Some(Person { name, home, shell })
}
fn run(p: Parsed<'_>) -> io::Result<()> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let long = p
        .options
        .iter()
        .rev()
        .find(|o| matches!(o.name, "long" | "short"))
        .is_some_and(|o| o.name == "long");
    let mut out = io::stdout().lock();
    if long {
        if p.operands.is_empty() {
            return Err(db::cli::usage(
                "no username specified; at least one must be specified when using -l",
            ));
        }
        for login in p.operands {
            let mut buf = b"Login name: ".to_vec();
            column(&mut buf, login.as_bytes(), 28);
            buf.extend_from_slice(b"In real life:  ");
            let Some(a) = person(login.as_bytes()) else {
                buf.extend_from_slice(b"???\n");
                out.write_all(&buf)?;
                continue;
            };
            buf.extend(a.name);
            buf.push(b'\n');
            if !has("brief") {
                buf.extend_from_slice(b"Directory: ");
                column(&mut buf, a.home.as_bytes(), 29);
                buf.extend_from_slice(b"Shell:  ");
                buf.extend(a.shell.as_bytes());
                buf.push(b'\n');
            }
            out.write_all(&buf)?;
            for (flag, file, title) in [
                ("hide-project", ".project", "Project: "),
                ("hide-plan", ".plan", "Plan:\n"),
            ] {
                if has(flag) {
                    continue;
                }
                if let Ok(mut f) = File::open(Path::new(&a.home).join(file)) {
                    write!(out, "{title}")?;
                    io::copy(&mut f, &mut out)?;
                }
            }
            writeln!(out)?;
        }
        return Ok(());
    }
    let fmt = db::login_time_format();
    let remote = !has("quiet") && !has("local");
    let names = remote && !has("omit-name");
    let idle = !has("quiet");
    if !has("no-heading") {
        write!(out, "Login    ")?;
        if names {
            write!(out, "Name                 ")?;
        }
        write!(out, "TTY      ")?;
        if idle {
            write!(out, "Idle   ")?;
        }
        writeln!(
            out,
            "When{}",
            if remote && fmt.starts_with("%b") {
                "         Where"
            } else if remote {
                "             Where"
            } else {
                ""
            }
        )?;
    }
    let zone = db::zone();
    let now = db::now();
    for r in db::current(None)?.iter().filter(|r| r.active()) {
        if !p.operands.is_empty() && !p.operands.iter().any(|s| s.as_bytes() == r.user) {
            continue;
        }
        let mut buf = Vec::new();
        column(&mut buf, &r.user, 8);
        buf.push(b' ');
        if names {
            let name = person(&r.user).map_or_else(|| b"                ???".to_vec(), |a| a.name);
            column(&mut buf, &name[..name.len().min(19)], 19);
            buf.push(b' ');
        }
        let dev = r.tty();
        buf.push(
            dev.as_ref()
                .map_or(b'?', |m| if m.mode() & 0o020 == 0 { b'*' } else { b' ' }),
        );
        column(&mut buf, &r.line, 8);
        buf.push(b' ');
        if idle {
            let age = dev.map(|m| now.saturating_sub(m.atime()).max(0));
            let text = match age {
                None => "?????".into(),
                Some(0..60) => String::new(),
                Some(s) if s >= 86400 => format!("{}d", s / 86400),
                Some(s) => format!("{:02}:{:02}", s / 3600, s / 60 % 60),
            };
            write!(buf, "{text:5}  ")?;
        }
        buf.extend(db::date(&zone, r.seconds, fmt).as_bytes());
        if remote && !r.host.is_empty() {
            buf.push(b' ');
            buf.extend(&r.host);
        }
        buf.push(b'\n');
        out.write_all(&buf)?;
    }
    Ok(())
}
const HELP: &str = "[-sfwiq] [USER]... | -l [-bhp] USER...
  -s   Show sessions (default)
  -l   Print account details
  -b   Omit home and shell
  -h   Omit .project
  -p   Omit .plan
  -f   Omit headings
  -w   Omit full names
  -i   Omit names and remote hosts
  -q   Also omit idle time";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    db::cli::command_with_hint(
        "pinky",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::short_only("long", 'l'),
            Spec::short_only("short", 's'),
            Spec::short_only("brief", 'b'),
            Spec::short_only("hide-project", 'h'),
            Spec::short_only("hide-plan", 'p'),
            Spec::short_only("no-heading", 'f'),
            Spec::short_only("omit-name", 'w'),
            Spec::short_only("local", 'i'),
            Spec::short_only("quiet", 'q'),
            Spec::new("help", None, Flag),
            Spec::new("version", None, Flag),
        ],
        HELP,
        run,
    )
}
