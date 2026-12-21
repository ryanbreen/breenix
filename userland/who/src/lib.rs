#![forbid(unsafe_code)]
use bu_opt::{Arg::Flag, Parsed, Spec};
use bu_utmp::{self as db, column};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    process::ExitCode,
};
const HELP: &str = "[OPTION]... [FILE | WORD WORD]
List login sessions, optionally from FILE. Two words imply -m.
  -a, --all        Include every event type and session detail
  -b, --boot       Show the boot time
  -d, --dead       Show terminated sessions
  -H, --heading    Label the columns
  -l, --login      List login prompts
  -m               Select the terminal on standard input
  -p, --process    Show processes started by init
  -q, --count      Give names and a total
  -r, --runlevel   Show run level changes
  -s, --short      Show the normal session fields
  -t, --time       Show clock changes
  -T, -w, --mesg   Mark terminals that accept messages
  -u, --users      Include idle time and process ID";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    db::cli::command_with_hint(
        "who",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::new("help", None, Flag),
            Spec::new("version", None, Flag),
            Spec::new("all", Some('a'), Flag),
            Spec::new("boot", Some('b'), Flag),
            Spec::new("dead", Some('d'), Flag),
            Spec::new("heading", Some('H'), Flag),
            Spec::new("login", Some('l'), Flag),
            Spec::short_only("mine", 'm'),
            Spec::new("process", Some('p'), Flag),
            Spec::new("count", Some('q'), Flag),
            Spec::new("runlevel", Some('r'), Flag),
            Spec::new("short", Some('s'), Flag),
            Spec::new("time", Some('t'), Flag),
            Spec::new("mesg", Some('T'), Flag),
            Spec::new("message", Some('w'), Flag),
            Spec::new("writable", None, Flag),
            Spec::new("users", Some('u'), Flag),
        ],
        HELP,
        run,
    )
}
fn run(p: Parsed<'_>) -> io::Result<()> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let file = match p.operands.as_slice() {
        [f] => Some(*f),
        [] | [_, _] => None,
        [_, _, extra, ..] => return Err(db::cli::extra_operand(extra)),
    };
    let mine = has("mine") || p.operands.len() == 2;
    let tty = mine
        .then(|| bu_sys::identity::session::terminal_name(0))
        .flatten();
    let records = db::current_or_empty(file)?;
    let selected = records.iter().filter(|r| {
        !mine
            || tty
                .as_ref()
                .is_some_and(|s| OsStr::new(s).as_encoded_bytes() == r.line)
    });
    let mut stdout = io::stdout().lock();
    if has("count") {
        let names: Vec<_> = selected
            .filter(|r| r.active())
            .map(|r| r.user.as_slice())
            .collect();
        stdout.write_all(&names.join(&b' '))?;
        return writeln!(stdout, "\n# users={}", names.len());
    }
    let all = has("all");
    let mark = all || has("mesg") || has("message") || has("writable");
    let idle = all || has("users") || has("login");
    let pid = idle || has("dead") || has("process");
    let types = [
        "", "runlevel", "boot", "time", "", "process", "login", "users", "dead",
    ];
    let users = has("short") || !types.iter().any(|k| has(k));
    let zone = db::zone();
    let now = db::now();
    let fmt = db::login_time_format();
    if has("heading") {
        write!(
            stdout,
            "NAME     {}LINE         TIME{}",
            if mark { "  " } else { "" },
            if fmt.starts_with("%b") {
                "        "
            } else {
                "            "
            }
        )?;
        if idle {
            write!(stdout, " IDLE  ")?;
        }
        if pid {
            write!(stdout, "        PID")?;
        }
        writeln!(
            stdout,
            " COMMENT{}",
            if all || has("dead") { "  EXIT" } else { "" }
        )?;
    }
    for r in selected {
        let Some(&key) = types.get(r.kind as usize) else {
            continue;
        };
        if key.is_empty()
            || !(all || has(key) || users && r.active())
            || r.kind == db::USER && !r.active()
        {
            continue;
        }
        let mut line = Vec::new();
        let device = r.active().then(|| r.tty()).flatten();
        let name = if r.kind == db::LOGIN {
            b"LOGIN".as_slice()
        } else if r.active() {
            r.user.as_slice()
        } else {
            b""
        };
        column(&mut line, name, 8);
        line.push(b' ');
        if mark {
            line.push(if !r.active() {
                b' '
            } else {
                device
                    .as_ref()
                    .map_or(b'?', |m| if m.mode() & 0o020 != 0 { b'+' } else { b'-' })
            });
            line.push(b' ');
        }
        let label = match r.kind {
            db::BOOT => b"system boot".to_vec(),
            db::NEW_TIME => b"clock change".to_vec(),
            db::RUN_LEVEL if r.pid as u8 == 0 => b"run-level".to_vec(),
            db::RUN_LEVEL => [b"run-level ".as_slice(), &[r.pid as u8]].concat(),
            _ => r.line.clone(),
        };
        column(&mut line, &label, 12);
        write!(line, " {}", db::date(&zone, r.seconds, fmt))?;
        if matches!(r.kind, db::USER | db::LOGIN | db::INIT | db::DEAD) {
            if idle {
                let value = if !r.active() {
                    String::new()
                } else if let Some(m) = device {
                    let age = now.saturating_sub(m.atime()).max(0);
                    match age {
                        0..60 => "  .  ".into(),
                        86400.. => " old ".into(),
                        _ => format!("{:02}:{:02}", age / 3600, age / 60 % 60),
                    }
                } else {
                    "  ?  ".into()
                };
                write!(line, " {value:5}")?;
            }
            if pid {
                write!(line, " {:>11}", r.pid)?;
            }
            if r.active() && !r.host.is_empty() {
                line.extend_from_slice(b" (");
                line.extend(&r.host);
                line.push(b')');
            }
            if !r.active() {
                line.extend_from_slice(b" id=");
                column(
                    &mut line,
                    r.id.split(|&b| b == 0).next().unwrap_or_default(),
                    4,
                );
            }
            if r.kind == db::DEAD {
                write!(line, "  term={} exit={}", r.termination, r.exit)?;
            }
        } else if r.kind == db::RUN_LEVEL && r.pid > 255 {
            line.extend_from_slice(b"                   last=");
            let previous = (r.pid >> 8) as u8;
            line.push(if previous == b'N' { b'S' } else { previous });
        }
        stdout.write_all(line.trim_ascii_end())?;
        writeln!(stdout)?;
    }
    Ok(())
}
