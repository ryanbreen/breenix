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
        if let Self::File(dev, ino) = self {
            return Ok(proc
                .metadata(format!("{}/exe", row.pid))
                .is_ok_and(|m| m.dev() == *dev && m.ino() == *ino));
        }
        let equal = |a: &[u8], b: &[u8]| {
            if icase {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        let full = (row.comm.len() == 15)
            .then(|| full_name(proc, row))
            .flatten();
        let subject = full.as_deref().unwrap_or(&row.comm);
        match self {
            Self::Pattern(re) => matches(re, subject, false),
            Self::Name(name) if full.is_none() && row.comm.len() == 15 && name.len() >= 15 => {
                Ok(!exact && equal(&name[..15], subject))
            }
            Self::Name(name) => Ok(equal(name, subject)),
            Self::File(..) => unreachable!(),
        }
    }
}

// Prefer the executable when argv has been rewritten. For an interpreter,
// the script is the first operand. Only expand a matching comm prefix.
fn full_name(proc: &Proc, row: &Stat) -> Option<Vec<u8>> {
    if let Ok(path) = proc.read_link(format!("{}/exe", row.pid)) {
        if let Some(name) = path
            .file_name()
            .filter(|n| n.as_bytes().starts_with(&row.comm))
        {
            return Some(name.as_bytes().to_vec());
        }
    }
    let argv = proc.cmdline(row.pid).ok()?;
    let program = argv.first()?;
    let script = argv.iter().skip(1).find(|arg| !arg.starts_with(b"-"));
    std::iter::once(program).chain(script).find_map(|arg| {
        let base = arg.rsplit(|&b| b == b'/').next()?;
        let name = base.strip_prefix(b"-").unwrap_or(base);
        name.starts_with(&row.comm).then(|| name.to_vec())
    })
}

fn confirm(row: &Stat, sig: i32, out: &mut dyn Write, input: &mut dyn BufRead) -> io::Result<bool> {
    out.write_all(if sig == SIGTERM { b"Kill " } else { b"Signal " })?;
    out.write_all(&printable(&row.comm, false))?;
    write!(out, "({}) ? (y/N) ", row.pid)?;
    out.flush()?;
    let mut response = Vec::new();
    input.read_until(b'\n', &mut response)?;
    Ok(matches!(response.first(), Some(b'y' | b'Y')))
}

pub fn run(proc: &Proc, args: Parsed<'_>, sig: i32) -> io::Result<bool> {
    let has = |name: &str| args.options.iter().any(|o| o.name == name);
    let mut uid = None;
    // psmisc 23.7 in the pinned image (bcapture --linux, a host without
    // SELinux): -Z is a selector that no process meets there, so a name
    // gets "no process found" and -Z alone exits 0 without signalling.
    // Breenix processes have no security context either.
    let mut context = false;
    for opt in &args.options {
        match opt.name {
            "context" => context = true,
            "ns" => return Err(syntax("namespace selection is unavailable")),
            "user" => uid = Some(account(proc, opt.value.unwrap().as_bytes(), false)?),
            _ => (),
        }
    }
    if uid.is_none() && args.operands.is_empty() {
        if context {
            return Ok(true);
        }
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
        if context || (uid.is_some() && owner(proc, row.pid, b"Uid", 0) != uid) {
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
        if has("interactive")
            && !confirm(&row, sig, &mut io::stdout().lock(), &mut io::stdin().lock())?
        {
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
            err.write_all(&printable(&row.comm, false))?;
            writeln!(err, "({pid}) with signal {sig}")?;
        }
        for i in matched {
            hit[i] = true
        }
        sent.push((pid, start(&row)));
    }
    // psmisc 23.7 in the pinned image reports a name with no process
    // accepted at the -i prompt, too.
    if !has("quiet") {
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

// psmisc 23.7 in the pinned image asks on stdout, with no newline, and names
// the action "Kill" only for SIGTERM, default or named (bcapture --linux of
// `killall -i peer`, with and without -s TERM and -s KILL, answered y and n,
// against the loopback peer driver running as process 1).
#[test]
fn prompt_names_the_signal_on_stdout() {
    let (proc, row) = fixture("prompt", "worker");
    for (sig, answer, prompt, accepted) in [
        (SIGTERM, &b"y\n"[..], "Kill worker(42) ? (y/N) ", true),
        (SIGKILL, &b"n\n"[..], "Signal worker(42) ? (y/N) ", false),
        (SIGKILL, &b""[..], "Signal worker(42) ? (y/N) ", false),
    ] {
        let mut out = Vec::new();
        assert_eq!(confirm(&row, sig, &mut out, &mut &answer[..]).unwrap(), accepted);
        assert_eq!(String::from_utf8(out).unwrap(), prompt);
    }
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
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

#[test]
fn long_script_and_executable_match_literals_and_patterns() {
    for (case, name, args) in [
        (
            "script",
            "long-running-backup.sh",
            "/bin/sh\0./long-running-backup.sh\0",
        ),
        ("login", "gnome-terminal-server", "-gnome-terminal-server\0"),
        ("title", "gnome-terminal-server", "changed title\0"),
    ] {
        let (proc, row) = fixture(case, &name[..15]);
        fs::write(proc.process(42).join("cmdline"), args).unwrap();
        if case == "title" {
            std::os::unix::fs::symlink(format!("/bin/{name}"), proc.process(42).join("exe"))
                .unwrap();
        }
        let pattern = regex(format!("^{name}$").as_bytes(), false).unwrap();
        for target in [Target::Name(name.as_bytes()), Target::Pattern(pattern)] {
            assert!(target.accepts(&proc, &row, false, true).unwrap(), "{case}");
        }
        fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
    }
}
