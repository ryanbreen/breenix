//! sulogin: root's password, or Control-D to go on, before a maintenance
//! shell on the console.
use super::{
    complain,
    config::Config,
    decimal, failed, has,
    input::{self, Held, Input, Stop},
    launch::{self, Session, Start},
    log, parse, quoted, root, value,
};
use bu_opt::{Arg, Spec};
use bu_sys::signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
use bu_utmp::session::{Origin, Store};
use libbreenix::accounts::{
    session::{self, LoginDefs, Status},
    Account,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

const NAME: &str = "sulogin";
const HELP: &str = "\
Usage: sulogin [OPTION]... [TTY]
Ask for root's password and start a maintenance shell on TTY, or on this
terminal. Control-D leaves without a shell.

  -e, --force              start the shell without a password when root's
                             account is locked or cannot be read
  -p, --login-shell        start a login shell
  -t, --timeout=SECONDS    leave when nothing is typed in this time
  -h, --help               show this help and exit
  -V, --version            show version information and exit

$SUSHELL or $sushell names the shell. The default is the one in root's
account, and then /bin/sh.
";
const SPECS: &[Spec] = &[
    Spec::new("force", Some('e'), Arg::Flag),
    Spec::new("login-shell", Some('p'), Arg::Flag),
    Spec::new("timeout", Some('t'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const PROMPT: &[u8] = b"Give root password for maintenance (or press Control-D to continue): ";

pub fn main(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match parse(NAME, version, HELP, SPECS, &args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    match run(&parsed) {
        Ok(status) => status.into(),
        Err(why) => {
            complain(NAME, &[&why]);
            ExitCode::FAILURE
        }
    }
}

fn run(parsed: &bu_opt::Parsed) -> Result<u8, Vec<u8>> {
    let timeout = value(parsed, "timeout")
        .map(|text| {
            decimal(text)
                .filter(|&n| n <= u32::MAX.into())
                .ok_or_else(|| quoted("invalid timeout argument", text.as_bytes()))
        })
        .transpose()?;
    if (session::real_uid(), bu_sys::user_ids().1) != (0, 0) {
        return Err("only superuser can run this program".into());
    }
    let text = |e: std::io::Error| e.to_string();
    if let Some(tty) = parsed.operands.first() {
        attach(tty)?;
    }
    let tty = session::terminal_name(0).unwrap_or_else(|| "-".into());
    let stdin = std::io::stdin();
    let signals = [SIGHUP, SIGTERM];
    let deadline = timeout
        .filter(|&n| n > 0)
        .map(|n| Instant::now() + Duration::from_secs(n));
    let input = Input::new(stdin.as_fd(), deadline, &signals);
    let ignored = Held::set(&[SIGINT, SIGQUIT, SIGTSTP], Sigaction::ignore()).map_err(text)?;
    let ending = input.catch().map_err(text)?;
    let stopped = |stop: Stop| match stop {
        Stop::Signal(sig) => input::die(sig),
        Stop::Failed(why) => Err(why.into()),
        Stop::End => Ok(0),
        Stop::Timeout => {
            input.print(b"\nTimed out.\n");
            Ok(0)
        }
    };

    let force = has(parsed, "force");
    let found = session::inspect(root(), "root");
    let usable = found
        .as_ref()
        .is_ok_and(|status| !status.entry.password_locked());
    if !usable && !force {
        let why: &[u8] = if found.is_ok() {
            b"root's account is locked, so there is no maintenance shell.\n"
        } else {
            b"root's account cannot be read, so there is no maintenance shell.\n"
        };
        input.print(why);
        input.print(b"Press Enter to continue.\n");
        return match input.line(1024) {
            Err(Stop::Signal(sig)) => input::die(sig),
            _ => Ok(1),
        };
    }
    if let Some(status) = found.as_ref().ok().filter(|_| usable) {
        if let Err(stop) = authenticate(&input, status, &tty) {
            return stopped(stop);
        }
    }
    log(
        NAME,
        "root",
        "root",
        &tty,
        None,
        if usable { "" } else { "force" },
    )
    .unwrap_or_else(|why| complain(NAME, &[b"auth log: ", why.as_bytes()]));
    drop((ignored, ending));

    let account = match found {
        Ok(status) => status.entry.account,
        Err(_) => Account {
            name: "root".into(),
            uid: 0,
            gid: 0,
            gecos: String::new(),
            home: "/root".into(),
            shell: "/bin/sh".into(),
            groups: vec![0],
        },
    };
    let chosen = ["SUSHELL", "sushell"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|shell| !shell.is_empty());
    let mut status = 1;
    // Each start returns only when its shell cannot run.
    for shell in [
        chosen,
        Some(OsString::from(&account.shell)),
        Some("/bin/sh".into()),
    ]
    .into_iter()
    .flatten()
    {
        let mut env = launch::login_env(&account, &Config::default(), Some("breenix"), |_| true);
        env.insert("SHELL".into(), shell.clone());
        status = Start {
            name: NAME,
            account: &account,
            umask: LoginDefs::read(root()).umask,
            limits: &[],
            enter_home: true,
            env,
            arg0: launch::arg0(&shell, has(parsed, "login-shell")),
            file: shell,
            args: Vec::new(),
            greet: None,
        }
        .run(Session::Same);
    }
    Ok(status)
}

fn authenticate(input: &Input<'_>, root_status: &Status, tty: &str) -> Result<(), Stop> {
    let defs = LoginDefs::read(root());
    loop {
        // Aging does not count here: this shell is for repairs.
        let secret = input.secret(PROMPT)?;
        if root_status.entry.secret_matches(&secret.0) {
            return Ok(());
        }
        drop(secret);
        let _ = log(NAME, "root", "root", tty, Some("password"), "");
        let origin = Origin::local(tty.as_bytes());
        let _ = Store(root()).refused(&origin, std::process::id(), b"root");
        defs.fail_wait();
        input.print(b"Login incorrect\n\n");
    }
}

/// Serve the named terminal in a session of its own.
fn attach(tty: &OsStr) -> Result<(), Vec<u8>> {
    let path = Path::new("/dev").join(tty);
    let fail = |e: std::io::Error| failed(path.as_os_str().as_bytes(), &e);
    if !bu_sys::launch::group_leader().map_err(fail)? {
        bu_sys::process::setsid().map_err(fail)?;
    }
    let file = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(fail)?;
    for target in 0..=2 {
        bu_sys::launch::redirect(&file, target).map_err(fail)?;
    }
    // A session that already has a terminal keeps it. The prompt still works.
    let _ = libbreenix::termios::set_controlling_terminal(libbreenix::types::Fd::STDIN);
    Ok(())
}
