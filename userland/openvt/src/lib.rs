//! openvt(1). The parent retains the original console for -sw and for
//! failed launches. No descriptor ever requests a session takeover.
#![forbid(unsafe_code)]
use bu_run::{fail, Flag, Required, Spec};
use bu_sys::{identity::session, launch};
use bu_vt as vt;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{self, Command, ExitCode},
};

const HELP: &str = "[-eflsuvw] [-c N] [--] [COMMAND [ARG ...]]
Connect all three standard streams to a free VT. COMMAND defaults to $SHELL.
  -c, --console=N  Select terminal N
  -f, --force      Allow an already open terminal without taking its session
  -e, --exec       Replace openvt directly
  -s, --switch     Display the chosen terminal
  -w, --wait       Wait for exit and undo a display switch
  -u, --user       Start a login shell for the active non-root VT owner
  -l, --login      Prefix the program name with a dash
  -v, --verbose    Report the terminal name";

fn invalid(reason: &str) -> ! {
    fail("openvt", reason, 1)
}

fn owner_login(control: &File, active: u8) -> io::Result<Command> {
    if bu_sys::user_ids() != (0, 0) {
        invalid("--user requires root")
    }
    let path = format!("/dev/tty{active}");
    let owner = fs::metadata(&path)?.uid();
    if owner == 0 {
        invalid("refusing a preauthenticated root login")
    }
    // Breenix proc_pid_stat(5) reports VT 1 under the console alias.
    let dev = fs::metadata(if active == 1 { "/dev/console" } else { &path })?.rdev();
    let proc = bu_proc::Proc::new("/");
    let matches = |s: &bu_proc::Stat| u64::from(s.tty) == dev && s.state != b'Z';
    let live = proc.select(matches)?.iter().any(|s| {
        let Ok(fields) = proc.status(s.pid) else {
            return false;
        };
        let Some(ids) = fields.get(b"Uid".as_slice()) else {
            return false;
        };
        let mut ids = ids.split(u8::is_ascii_whitespace).filter(|v| !v.is_empty());
        let uid = owner.to_string();
        // proc_pid_status(5): both real and effective IDs must match.
        ids.next() == Some(uid.as_bytes())
            && ids.next() == Some(uid.as_bytes())
            && proc
                .stat(s.pid)
                .is_ok_and(|again| matches(&again) && again.field(22) == s.field(22))
    });
    if !live || vt::state(control)?.0 != active || fs::metadata(path)?.uid() != owner {
        invalid("no matching session on the foreground terminal")
    }
    let Some(account) = session::account_by_uid(Path::new("/"), owner) else {
        invalid("unknown terminal owner")
    };
    if account.uid != owner
        || OsStr::new(&account.name)
            .as_encoded_bytes()
            .starts_with(b"-")
        || account.name.is_empty()
    {
        invalid("invalid terminal owner")
    }
    // Breenix login has no -f. su -l from real root uses the same session
    // validation, clean login environment and credential drop.
    let mut cmd = Command::new("/bin/su");
    cmd.arg("-l")
        .arg(&account.name)
        .env_clear()
        .env("TERM", "breenix");
    Ok(cmd)
}

fn program(words: &[&OsStr], login: bool) -> Command {
    let shell;
    let (file, args) = match words.split_first() {
        Some((file, args)) => (*file, args),
        None => {
            shell = std::env::var_os("SHELL")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| invalid("SHELL is not set"));
            (shell.as_os_str(), &[][..])
        }
    };
    let mut cmd = Command::new(file);
    cmd.args(args);
    if login {
        let mut arg0 = OsString::from("-");
        arg0.push(Path::new(file).file_name().unwrap_or(file));
        cmd.arg0(arg0);
    }
    cmd
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = vt::options(
        "openvt",
        env!("CARGO_PKG_VERSION"),
        &args,
        [
            Spec::new("console", Some('c'), Required),
            Spec::new("force", Some('f'), Flag),
            Spec::new("exec", Some('e'), Flag),
            Spec::new("switch", Some('s'), Flag),
            Spec::new("wait", Some('w'), Flag),
            Spec::new("login", Some('l'), Flag),
            Spec::new("user", Some('u'), Flag),
            Spec::new("verbose", Some('v'), Flag),
        ],
        HELP,
    );
    let has = |name| p.options.iter().any(|o| o.name == name);
    let mut selected = None;
    for word in p.options.iter().filter_map(|o| o.value) {
        selected = Some(vt::number("openvt", word, false))
    }
    if has("user") && (selected.is_some() || has("login") || !p.operands.is_empty()) {
        invalid("--user cannot be combined with -c, -l or a command")
    }
    if has("exec") && has("wait") {
        invalid("--exec cannot wait for a child")
    }
    let control = vt::control(None);
    let (saved, mask) = vt::checked("openvt", "VT_GETSTATE", vt::state(&control));
    let mut cmd = if has("user") {
        vt::checked("openvt", "foreground session", owner_login(&control, saved))
    } else {
        program(&p.operands, has("login"))
    };
    let n = selected.unwrap_or_else(|| {
        vt::checked("openvt", "VT_OPENQRY", vt::free(&control))
            .unwrap_or_else(|| invalid("no free virtual terminal"))
    });
    let path = format!("/dev/tty{n}");
    let busy = mask & (1 << n) != 0;
    if busy && !has("force") {
        invalid(&format!("{path}: Device or resource busy"))
    }
    let tty = vt::checked("openvt", &path, vt::open(&path, true));
    cmd.stdin(vt::checked("openvt", &path, tty.try_clone()))
        .stdout(vt::checked("openvt", &path, tty.try_clone()))
        .stderr(tty);
    let direct = has("exec");
    if !direct {
        vt::checked("openvt", "SIGCHLD", bu_sys::default_sigchld());
        launch::new_session(&mut cmd, false);
    } else if !vt::checked("openvt", "getpgrp", launch::group_leader()) {
        vt::checked("openvt", "setsid", launch::session(false));
    }
    // TIOCSCTTY with argument 0 resolves concurrent free-VT claims
    // without stealing a terminal. -f on a busy VT redirects stdio only.
    if !busy {
        launch::controlling_stdout(&mut cmd)
    }
    if has("verbose") {
        eprintln!("openvt: using {path}")
    }
    let switch = has("switch") && saved != n;
    let restore = || {
        if switch {
            vt::checked("openvt", "restore terminal", vt::switch(&control, saved))
        }
    };
    if switch {
        if let Err(e) = vt::switch(&control, n) {
            restore();
            fail("openvt", bu_run::file_error(&e), 1)
        }
    }
    let result = if direct {
        Err(cmd.exec())
    } else if has("wait") {
        cmd.spawn().map(Some)
    } else {
        // The new session outlives openvt. Its children are reaped by init.
        cmd.spawn().map(|_| None)
    };
    let child = result.unwrap_or_else(|e| {
        restore();
        bu_run::launch_error("openvt", &cmd, e)
    });
    if let Some(mut child) = child {
        drop(cmd);
        let status = child.wait();
        restore();
        process::exit(bu_run::status(vt::checked("openvt", "wait", status)));
    }
    ExitCode::SUCCESS
}
