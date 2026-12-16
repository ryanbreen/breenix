//! psmisc killall(1).
use super::*;
use std::{io::BufRead, os::unix::fs::MetadataExt};

pub fn options() -> Vec<Spec> {
    vec![
        Spec::new("exact", Some('e'), Flag),
        Spec::new("interactive", Some('i'), Flag),
        Spec::new("ignore-case", Some('I'), Flag),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("regexp", Some('r'), Flag),
        Spec::new("signal", Some('s'), Required),
        Spec::new("user", Some('u'), Required),
        Spec::new("wait", Some('w'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("context", Some('Z'), Required),
        Spec::new("ns", Some('n'), Required),
    ]
}

pub const HELP: &str = "Usage: killall [-SIGNAL | -s SIGNAL] [-iIeqrvw] [-u USER] [NAME ...]
Send TERM unless another signal is given. With -u alone, select all processes of USER.
-r reads names as extended expressions, -I ignores case, -e skips uncertain long names.
-i asks before each signal, -w waits for removal, -v reports success, -q hides missing names.";

enum Target<'a> {
    Pattern(Regex),
    File(u64, u64),
    Name(&'a [u8]),
}

impl Target<'_> {
    fn accepts(&self, proc: &Proc, row: &Stat, icase: bool, exact: bool) -> io::Result<bool> {
        match self {
            Self::Pattern(re) => matches(re, &row.comm, false),
            Self::File(dev, ino) => Ok(fs::metadata(proc.process(row.pid).join("exe"))
                .is_ok_and(|m| m.dev() == *dev && m.ino() == *ino)),
            Self::Name(name) => {
                let equal = |a: &[u8], b: &[u8]| {
                    if icase {
                        a.eq_ignore_ascii_case(b)
                    } else {
                        a == b
                    }
                };
                // killall(1), --exact: comm is limited to 15 bytes.
                if name.len() < 15 || row.comm.len() != 15 {
                    return Ok(equal(name, &row.comm));
                }
                if !equal(&name[..15], &row.comm) {
                    return Ok(false);
                }
                let argv = proc.cmdline(row.pid).unwrap_or_default();
                let Some(program) = argv.first().filter(|arg| !arg.is_empty()) else {
                    return Ok(!exact);
                };
                Ok(equal(name, program.rsplit(|&b| b == b'/').next().unwrap()))
            }
        }
    }
}

fn confirm(row: &Stat) -> io::Result<bool> {
    let mut err = io::stderr().lock();
    err.write_all(b"Kill ")?;
    err.write_all(&row.comm)?;
    writeln!(err, "({}) ? (y/N)", row.pid)?;
    err.flush()?;
    let mut response = Vec::new();
    io::stdin().lock().read_until(b'\n', &mut response)?;
    Ok(matches!(response.first(), Some(b'y' | b'Y')))
}

pub fn run(proc: &Proc, args: Parsed<'_>, sig: i32) -> io::Result<bool> {
    let has = |name: &str| args.options.iter().any(|o| o.name == name);
    let mut uid = None;
    for opt in &args.options {
        match opt.name {
            "context" => return Err(syntax("SELinux is unavailable")),
            "ns" => return Err(syntax("namespace selection is unavailable")),
            "user" => uid = Some(account(opt.value.unwrap().as_bytes(), false)?),
            _ => (),
        }
    }
    if uid.is_none() && args.operands.is_empty() {
        return Err(syntax("specify a name or user"));
    }
    let icase = has("ignore-case");
    let mut targets = Vec::new();
    for arg in &args.operands {
        let name = arg.as_bytes();
        targets.push(if has("regexp") {
            Target::Pattern(regex(name, icase)?)
        } else if name.contains(&b'/') {
            let m = fs::metadata(arg)?;
            Target::File(m.dev(), m.ino())
        } else {
            Target::Name(name)
        })
    }
    let mut hit = vec![false; targets.len()];
    let mut sent = Vec::new();
    let me = std::process::id();
    for row in proc.select(|s| s.pid != me && s.pid > 0 && s.pid <= i32::MAX as u32)? {
        if uid.is_some() && owner(proc, row.pid, b"Uid", 0) != uid {
            continue;
        }
        let mut matched = Vec::new();
        for (i, target) in targets.iter().enumerate() {
            if target.accepts(proc, &row, icase, has("exact"))? {
                matched.push(i)
            }
        }
        if !targets.is_empty() && matched.is_empty() {
            continue;
        }
        if has("interactive") && !confirm(&row)? {
            continue;
        }
        if !still_selected(proc, &row) {
            continue;
        }
        let pid = row.pid as i32;
        if let Err(e) = kill(pid, sig) {
            eprintln!("killall: {pid}: {e}");
            continue;
        }
        if has("verbose") {
            let mut err = io::stderr().lock();
            err.write_all(b"Killed ")?;
            err.write_all(&row.comm)?;
            writeln!(err, "({pid}) with signal {sig}")?;
        }
        for i in matched {
            hit[i] = true
        }
        sent.push((pid, start(&row)));
    }
    if !has("quiet") && !has("interactive") {
        let mut err = io::stderr().lock();
        for (arg, found) in args.operands.iter().zip(&hit) {
            if !found {
                err.write_all(arg.as_bytes())?;
                err.write_all(b": no process found\n")?
            }
        }
    }
    let success = !sent.is_empty() && hit.iter().all(|&v| v);
    if has("wait") {
        wait_for(proc, sent, false)?
    }
    Ok(success)
}

#[test]
fn truncated_prefix_is_not_the_program() {
    let (proc, row) = fixture("prefix", "systemd-resolve");
    let target = Target::Name(&row.comm);
    for exact in [false, true] {
        fs::write(proc.process(42).join("cmdline"), b"/bin/systemd-resolved\0").unwrap();
        assert!(!target.accepts(&proc, &row, false, exact).unwrap());
        fs::write(proc.process(42).join("cmdline"), b"/bin/systemd-resolve\0").unwrap();
        assert!(target.accepts(&proc, &row, false, exact).unwrap());
    }
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}
