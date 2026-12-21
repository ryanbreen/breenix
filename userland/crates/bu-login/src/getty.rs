//! getty and agetty: ask for a login name on a terminal, then become login.
//!
//! Before the prompt a terminal that the last session left owned by its
//! account is returned to root (mode 0620, group tty) and the logout is
//! recorded (`docs/users/design.md`, section 3). Then the terminal is revoked
//! from the descriptions still open on it (vhangup), so a process left from
//! the last session cannot read the next login's input. The first prompt is
//! drawn on a cleared screen. The acquisition marker goes to the service log,
//! not to the terminal.
use super::{
    bytes, complain,
    config::Config,
    decimal, failed, has,
    input::{Held, Input, Stop},
    issue, parse, quoted, root, session, value,
};
use bu_opt::{Arg, Parsed, Spec};
use bu_sys::{
    accounts::session as sys,
    signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTSTP},
    terminal::{cc, iflag, lflag, oflag, O_NOCTTY, TCSADRAIN, TCSAFLUSH, TCSANOW},
    Termios,
};
use bu_utmp::session::{Origin, Store};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path},
    process::{Command, ExitCode},
    time::{Duration, Instant},
};

const PROMPT: &[u8] = b"Breenix login: ";
/// The first prompt starts on a blank screen in the terminal's initial state.
/// ECMA-48 CAN ends a control string or sequence the last session left
/// unfinished (an OSC title, a DCS, a CSI without its final byte), which would
/// otherwise swallow what follows. RIS (reset to initial state) drops what the
/// last session left set (a concealing or reverse pen, the alternate screen,
/// a scroll region, a hidden cursor). CUP (cursor to row 1, column 1) and ED 2
/// (erase the whole display) erase the terminal's earlier output (boot or
/// service messages, the last session's output) from the login screen. One
/// write keeps the reset, the clear, and the prompt together. The service log
/// copy gets the prompt alone. The host name replaces the default prompt on a
/// system that has one.
const FIRST_PROMPT: &[u8] = b"\x18\x1bc\x1b[H\x1b[2JBreenix login: ";
const NAME_LIMIT: usize = 64;

const HELP: &str = "\
Usage: NAME [OPTION]... LINE [BAUD[,BAUD]...] [TERM]
  or:  NAME [OPTION]... BAUD[,BAUD]... LINE [TERM]
Open the terminal LINE, ask for a login name, and run login.
LINE is a name under /dev, or - for standard input. getty without a LINE
serves tty1.

  -8, --8bits                  treat the line as 8-bit clean
  -a, --autologin=USER         log USER in without asking for a password
  -c, --noreset                keep the control modes of the line
  -E, --remote                 pass --host and --nohostname on to login
  -f, --issue-file=LIST        show these files and directories, separated by
                                 colons, instead of /etc/issue
      --show-issue             print the issue text and exit
  -h, --flow-control           use RTS/CTS flow control
  -H, --host=HOST              record HOST as where the user comes from
  -i, --noissue                do not show the issue text
  -I, --init-string=STRING     send STRING first; \\NNN is an octal byte
  -J, --noclear                do not clear the screen
  -l, --login-program=FILE     run FILE instead of /bin/login
  -L, --local-line[=WHEN]      ignore carrier detect: always, never, or auto
  -m, --extract-baud           read the speed from a modem's CONNECT message
      --list-speeds            list the supported speeds and exit
  -n, --skip-login             do not ask for a login name
  -N, --nonewline              do not print a newline before the issue text
  -o, --login-options=OPTIONS  pass OPTIONS to login; \\u is the login name
  -p, --login-pause            wait for a key before the login
  -r, --chroot=DIR             change the root directory to DIR
  -R, --hangup                 hang the line up first (always done)
  -s, --keep-baud              try the current speed before BAUD
  -t, --timeout=SECONDS        give up when no name is typed in this time
  -U, --detect-case            accept a terminal that has only capitals
  -w, --wait-cr                wait for a line end before the issue text
      --nohints                accepted; no hints are printed
      --nohostname             leave the host name out of the prompt
      --long-hostname          show the host name with its domain
      --erase-chars=CHARS      also erase a character at any of CHARS
      --kill-chars=CHARS       also erase the name at any of CHARS
      --nologin-message=TEXT   show TEXT while the login program is missing
      --chdir=DIR              change to DIR before the login
      --delay=SECONDS          wait before opening the line
      --nice=NUMBER            run login at this priority
      --reload                 unsupported: the prompt is not redrawn
      --help                   show this help and exit
      --version                show version information and exit
";
const SPECS: &[Spec] = &[
    Spec::new("8bits", Some('8'), Arg::Flag),
    Spec::new("autologin", Some('a'), Arg::Required),
    Spec::new("noreset", Some('c'), Arg::Flag),
    Spec::new("remote", Some('E'), Arg::Flag),
    Spec::new("issue-file", Some('f'), Arg::Required),
    Spec::new("show-issue", None, Arg::Flag),
    Spec::new("flow-control", Some('h'), Arg::Flag),
    Spec::new("host", Some('H'), Arg::Required),
    Spec::new("noissue", Some('i'), Arg::Flag),
    Spec::new("init-string", Some('I'), Arg::Required),
    Spec::new("noclear", Some('J'), Arg::Flag),
    Spec::new("login-program", Some('l'), Arg::Required),
    Spec::new("local-line", Some('L'), Arg::Optional),
    Spec::new("extract-baud", Some('m'), Arg::Flag),
    Spec::new("list-speeds", None, Arg::Flag),
    Spec::new("skip-login", Some('n'), Arg::Flag),
    Spec::new("nonewline", Some('N'), Arg::Flag),
    Spec::new("login-options", Some('o'), Arg::Required),
    Spec::new("login-pause", Some('p'), Arg::Flag),
    Spec::new("chroot", Some('r'), Arg::Required),
    Spec::new("hangup", Some('R'), Arg::Flag),
    Spec::new("keep-baud", Some('s'), Arg::Flag),
    Spec::new("timeout", Some('t'), Arg::Required),
    Spec::new("detect-case", Some('U'), Arg::Flag),
    Spec::new("wait-cr", Some('w'), Arg::Flag),
    Spec::new("nohints", None, Arg::Flag),
    Spec::new("nohostname", None, Arg::Flag),
    Spec::new("long-hostname", None, Arg::Flag),
    Spec::new("erase-chars", None, Arg::Required),
    Spec::new("kill-chars", None, Arg::Required),
    Spec::new("nologin-message", None, Arg::Required),
    Spec::new("chdir", None, Arg::Required),
    Spec::new("delay", None, Arg::Required),
    Spec::new("nice", None, Arg::Required),
    Spec::new("reload", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

/// termios(3) speeds and their c_cflag codes in the Linux ABI. Elsewhere the
/// speed fields hold the rate itself.
const SPEEDS: [(u32, u32); 30] = [
    (50, 1),
    (75, 2),
    (110, 3),
    (134, 4),
    (150, 5),
    (200, 6),
    (300, 7),
    (600, 8),
    (1200, 9),
    (1800, 10),
    (2400, 11),
    (4800, 12),
    (9600, 13),
    (19200, 14),
    (38400, 15),
    (57600, 0x1001),
    (115200, 0x1002),
    (230400, 0x1003),
    (460800, 0x1004),
    (500000, 0x1005),
    (576000, 0x1006),
    (921600, 0x1007),
    (1000000, 0x1008),
    (1152000, 0x1009),
    (1500000, 0x100a),
    (2000000, 0x100b),
    (2500000, 0x100c),
    (3000000, 0x100d),
    (3500000, 0x100e),
    (4000000, 0x100f),
];
/// termios(3) control and case flags that the terminal module does not name,
/// in the Linux ABI (which Breenix shares).
#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod flag {
    pub const CBAUD: u32 = 0x100f;
    pub const CS7: u32 = 0x20;
    pub const CS8: u32 = 0x30;
    pub const CSIZE: u32 = 0x30;
    pub const CREAD: u32 = 0x80;
    pub const PARENB: u32 = 0x100;
    pub const PARODD: u32 = 0x200;
    pub const HUPCL: u32 = 0x400;
    pub const CLOCAL: u32 = 0x800;
    pub const CRTSCTS: u32 = 0x8000_0000;
    pub const IUCLC: u32 = 0x200;
    pub const OLCUC: u32 = 2;
    pub const XCASE: u32 = 4;
}
/// The same flags in the BSD termios(4) layout of macOS and FreeBSD. The
/// speed is kept outside c_cflag, and there are no upper-case-only modes.
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
mod flag {
    pub const CBAUD: u32 = 0;
    pub const CS7: u32 = 0x200;
    pub const CS8: u32 = 0x300;
    pub const CSIZE: u32 = 0x300;
    pub const CREAD: u32 = 0x800;
    pub const PARENB: u32 = 0x1000;
    pub const PARODD: u32 = 0x2000;
    pub const HUPCL: u32 = 0x4000;
    pub const CLOCAL: u32 = 0x8000;
    pub const CRTSCTS: u32 = 0x30000;
    pub const IUCLC: u32 = 0;
    pub const OLCUC: u32 = 0;
    pub const XCASE: u32 = 0;
}
/// What to do after a 7-bit name, as its typist's terminal showed it.
#[derive(Default, Debug, PartialEq, Eq)]
struct Seen {
    even: bool,
    odd: bool,
    capitals: bool,
}

fn check<T, E: std::fmt::Display>(result: Result<T, E>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}

/// The supervisor's copies of the standard output and error streams. Getty
/// owns the terminal while it asks for a name, so its own output goes here.
/// The copies close when login starts.
struct Logs {
    output: Option<File>,
    errors: Option<File>,
}
impl Logs {
    fn open() -> Self {
        let captured = std::env::var_os("BREENIX_SERVICE_LOG").is_some();
        let copy = |fd: BorrowedFd<'_>| {
            let fd = captured.then(|| fd.try_clone_to_owned().ok()).flatten();
            fd.map(File::from)
        };
        Self {
            output: copy(std::io::stdout().as_fd()),
            errors: copy(std::io::stderr().as_fd()),
        }
    }
    fn output(&mut self, text: &[u8]) -> Result<(), String> {
        self.output
            .as_mut()
            .map_or(Ok(()), |log| check(log.write_all(text)))
    }
    fn warn(&mut self, what: &str, why: &str) {
        if let Some(log) = &mut self.errors {
            let _ = writeln!(log, "getty: {what}: {why}");
        }
    }
}

pub fn getty(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    main("getty", version, argv)
}
pub fn agetty(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    main("agetty", version, argv)
}
fn main(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match parse(name, version, &HELP.replace("NAME", name), SPECS, &args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let mut logs = Logs::open();
    if let Err(e) = run(name, &parsed, &mut logs) {
        // A supervised getty's error is a diagnostic for its service log, not
        // the login screen (ruling DEV-235). An unsupervised one has only its
        // terminal to report on.
        match &mut logs.errors {
            Some(log) => {
                let _ = log.write_all(&[name.as_bytes(), b": ", &e, b"\n"].concat());
            }
            None => complain(name, &[&e]),
        }
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// The terminal and how to talk to it.
struct Setup<'a> {
    /// The name under /dev.
    line: &'a [u8],
    speeds: Vec<u32>,
    term: Option<&'a OsStr>,
    serial: bool,
}

fn run(name: &str, parsed: &Parsed, logs: &mut Logs) -> Result<(), Vec<u8>> {
    if has(parsed, "list-speeds") {
        for (speed, _) in SPEEDS {
            check(writeln!(std::io::stdout(), "{speed:>10}"))?;
        }
        return Ok(());
    }
    if has(parsed, "reload") {
        return Err("--reload is not supported".into());
    }
    let seconds = |option: &str| -> Result<Option<Duration>, Vec<u8>> {
        let Some(text) = value(parsed, option) else {
            return Ok(None);
        };
        let number = decimal(text).filter(|&n| n <= u32::MAX.into());
        number
            .map(|n| Some(Duration::from_secs(n)))
            .ok_or_else(|| quoted(&format!("invalid {option} argument"), bytes(text)))
    };
    let (timeout, delay) = (seconds("timeout")?, seconds("delay")?);
    let nice = value(parsed, "nice")
        .map(|text| {
            text.to_str()
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or(text)
        })
        .transpose()
        .map_err(|text| quoted("invalid nice argument", bytes(text)))?;
    let local = match value(parsed, "local-line").map(bytes) {
        None if has(parsed, "local-line") => Some(true),
        Some(b"always") => Some(true),
        Some(b"never") => Some(false),
        None | Some(b"auto") => None,
        Some(_) => return Err("invalid argument of --local-line".into()),
    };
    if has(parsed, "show-issue") {
        let tty = session::stdin_terminal().unwrap_or_default();
        let text = issue_text(parsed, tty.as_bytes(), None);
        return Ok(check(std::io::stdout().write_all(&text))?);
    }
    let mut setup = arguments(name, &parsed.operands)?;
    if let Some(delay) = delay {
        std::thread::sleep(delay);
    }
    let name;
    if setup.line == b"-" {
        name = session::stdin_terminal().ok_or("standard input is not a terminal")?;
        setup.line = name.as_bytes();
        let line = check(std::io::stdin().as_fd().try_clone_to_owned())?;
        check(install(File::from(line), 1..=2))?;
    } else {
        acquire(setup.line, logs)?;
    }
    let local_name = setup.line == b"console"
        || setup
            .line
            .strip_prefix(b"tty")
            .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit));
    setup.serial = !local_name && !setup.line.starts_with(b"pts/");
    let _signals = check(Held::set(
        &[SIGHUP, SIGINT, SIGQUIT, SIGTSTP],
        Sigaction::default_action(),
    ))?;
    let mut speed = modes(parsed, &setup, local)?;
    // agetty(8): with --keep-baud the line's own speed ends the list, so more
    // BREAKs return to it.
    if has(parsed, "keep-baud") && !setup.speeds.is_empty() {
        setup
            .speeds
            .extend(speed.filter(|speed| !setup.speeds.contains(speed)));
    }
    if local_name {
        check(sys::console_input_proof(std::io::stdin().as_fd(), 0))?;
    }
    // The acquisition marker is for the service log only. The terminal gets
    // the login prompt.
    logs.output(b"[getty] console acquired\n")?;
    let origin = Origin {
        host: value(parsed, "host").map(bytes).unwrap_or_default(),
        ..Origin::local(setup.line)
    };
    if let Err(e) = Store(root()).waiting(&origin, std::process::id()) {
        logs.warn("login records", &e.to_string());
    }
    if let Some(root) = value(parsed, "chroot") {
        let path = check(CString::new(root.as_bytes()))?;
        check(bu_sys::process::chroot(&path))?;
        check(std::env::set_current_dir("/"))?;
    }
    if let Some(dir) = value(parsed, "chdir") {
        std::env::set_current_dir(dir).map_err(|e| failed(bytes(dir), &e))?;
    }
    if let Some(nice) = nice {
        check(bu_sys::process::setpriority(
            bu_sys::process::Scope::Process,
            0,
            nice,
        ))?;
    }

    let stdin = std::io::stdin();
    let input = Input::new(
        stdin.as_fd(),
        timeout.map(|limit| Instant::now() + limit),
        &[],
    );
    let asked = Dialog {
        parsed,
        setup: &setup,
        input: &input,
        logs,
    }
    .ask(&mut speed);
    let name = match asked {
        Ok(name) => name,
        Err(Stop::End | Stop::Timeout | Stop::Signal(_)) => return Ok(()),
        Err(Stop::Failed(why)) => return Err(why.into()),
    };
    // The reference hands login a line with flow control both ways and
    // ECHOKE, and without the extended input functions (IEXTEN).
    change(|t| {
        t.c_iflag |= iflag::ICRNL | iflag::IXON | crate::tflag::IXOFF;
        t.c_lflag = t.c_lflag & !lflag::IEXTEN | crate::tflag::ECHOKE;
    })
    .map_err(|stop| match stop {
        Stop::Failed(why) => why.into_bytes(),
        _ => b"terminal: modes not set".to_vec(),
    })?;
    let program = value(parsed, "login-program").unwrap_or(OsStr::new("/bin/login"));
    let mut command = Command::new(program);
    command
        .args(login_arguments(parsed, name.as_deref()))
        .env_remove("BREENIX_SERVICE_LOG");
    let term = std::env::var_os("TERM").filter(|term| !term.is_empty());
    let fallback = if setup.serial { "vt100" } else { "breenix" };
    command.env(
        "TERM",
        setup
            .term
            .or(term.as_deref())
            .unwrap_or(OsStr::new(fallback)),
    );
    let error = command.exec();
    Err(failed(&[bytes(program), b": can't exec"].concat(), &error))
}

/// LINE [BAUD] [TERM], or BAUD LINE [TERM].
fn arguments<'a>(name: &str, operands: &[&'a OsStr]) -> Result<Setup<'a>, Vec<u8>> {
    let is_speed = |word: &OsStr| {
        let word = word.as_bytes();
        word.first().is_some_and(u8::is_ascii_digit)
            && word.iter().all(|b| b.is_ascii_digit() || *b == b',')
    };
    let (line, baud, term) = match *operands {
        // Keep the login's descriptors on its numbered terminal. /dev/console
        // is a redirectable alias (console contract 1.2).
        [] if name == "getty" => (OsStr::new("tty1"), None, None),
        [] => return Err("not enough arguments".into()),
        [line] if !is_speed(line) => (line, None, None),
        [baud, line] if is_speed(baud) => (line, Some(baud), None),
        [baud, line, term] if is_speed(baud) => (line, Some(baud), Some(term)),
        [line, baud] if is_speed(baud) => (line, Some(baud), None),
        [line, baud, term] if is_speed(baud) => (line, Some(baud), Some(term)),
        [line, term] if !is_speed(line) => (line, None, Some(term)),
        _ => return Err("expected a line, a speed, and a terminal type".into()),
    };
    let path = Path::new(line);
    let path = path.strip_prefix("/dev").unwrap_or(path);
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(quoted("invalid line", bytes(line)));
    }
    let speeds = baud
        .map(OsStr::as_bytes)
        .unwrap_or_default()
        .split(|&b| b == b',')
        .filter(|word| !word.is_empty())
        .map(|word| {
            decimal(OsStr::from_bytes(word))
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| code(*n).is_some())
                .ok_or_else(|| [b"bad speed: ", word].concat())
        })
        .collect::<Result<_, _>>()?;
    Ok(Setup {
        line: path.as_os_str().as_bytes(),
        speeds,
        term,
        serial: false,
    })
}
fn code(speed: u32) -> Option<u32> {
    SPEEDS.iter().find(|s| s.0 == speed).map(|s| s.1)
}

/// Make the line this session's controlling terminal, taken back from
/// whoever still has it open.
fn acquire(line: &[u8], logs: &mut Logs) -> Result<(), Vec<u8>> {
    let name = std::str::from_utf8(line).map_err(|_| quoted("invalid line", line))?;
    let path = format!("/dev/{name}");
    let open = || {
        File::options()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(&path)
            .map_err(|e| format!("{path}: {e}"))
    };
    // Init detached its session before spawning us. Repeating this on a
    // respawn also acquires the terminal after the previous session leader
    // exits. A leader keeps the session it has.
    let sid = std::process::id() as i32;
    if let Err(e) = bu_sys::process::setsid() {
        if !bu_sys::launch::group_leader().unwrap_or(false) {
            return Err(e.to_string().into());
        }
    }
    let line = open()?;
    if !bu_sys::isatty(line.as_fd()) {
        return Err(format!("{path}: not a tty").into());
    }
    check(sys::set_controlling_terminal(line.as_fd()))?;
    // Give the line back to root first, so the last session's account cannot
    // open it again, then revoke it from the descriptions still open on it, so
    // a process left from that session can neither read the next login's input
    // nor write to its screen, and open it again for this session.
    return_terminal(line.as_fd(), logs)?;
    // The hangup also sends SIGHUP to this session.
    let ignored = check(Held::set(&[SIGHUP], Sigaction::ignore()))?;
    check(sys::hang_up().map_err(|e| format!("revoke {path}: {e}")))?;
    drop(line);
    let line = open()?;
    drop(ignored);
    check(install(line, 0..=2))?;
    let stdin = std::io::stdin();
    if sys::foreground_group(stdin.as_fd()).is_err() {
        check(sys::set_controlling_terminal(stdin.as_fd()))?;
    }
    check(sys::set_foreground_group(stdin.as_fd(), sid))?;
    if check(sys::foreground_group(stdin.as_fd()))? != sid {
        return Err("console foreground group differs".into());
    }
    Ok(())
}

/// Make the standard descriptors in `targets` copies of `line`. A line opened
/// on one of them stays open as it.
fn install(line: File, targets: std::ops::RangeInclusive<u32>) -> std::io::Result<()> {
    for target in targets {
        bu_sys::launch::redirect(&line, target)?;
    }
    if line.as_raw_fd() <= 2 {
        let _ = line.into_raw_fd();
    }
    Ok(())
}

/// The previous session's account still owns the terminal: give it back to
/// root and record the logout.
fn return_terminal(fd: BorrowedFd<'_>, logs: &mut Logs) -> Result<(), String> {
    let Some(owner) = session::terminal_owner(fd).filter(|uid| *uid != 0) else {
        return Ok(());
    };
    session::return_terminal(fd)?;
    let name = session::account_by_uid(root(), owner).map(|a| a.name);
    let name = name.unwrap_or_else(|| owner.to_string());
    let tty = session::terminal_name(fd).unwrap_or_else(|| "-".into());
    let record = bu_accounts::session::Record {
        program: "getty",
        user: &name,
        target: &name,
        tty: &tty,
        refused: None,
        cmd: "logout",
    };
    if let Err(why) = bu_accounts::log(root(), &record) {
        logs.warn("auth log", &why);
    }
    Ok(())
}

/// Put the line in the state a login starts from. The result is its speed.
fn modes(parsed: &Parsed, setup: &Setup<'_>, local: Option<bool>) -> Result<Option<u32>, String> {
    let stdin = std::io::stdin();
    let mut t = check(bu_sys::terminal_attributes(stdin.as_fd()))?;
    t.c_iflag = iflag::ICRNL;
    t.c_oflag = oflag::OPOST | oflag::ONLCR;
    t.c_lflag =
        lflag::ICANON | lflag::ISIG | lflag::IEXTEN | lflag::ECHO | lflag::ECHOE | lflag::ECHOK;
    t.c_cc[cc::VINTR] = 3;
    t.c_cc[cc::VQUIT] = 28;
    t.c_cc[cc::VERASE] = 127;
    t.c_cc[cc::VKILL] = 21;
    t.c_cc[cc::VEOF] = 4;
    t.c_cc[cc::VSUSP] = 26;
    // Login defaults for a subsequent noncanonical read (console contract 1.1).
    t.c_cc[cc::VMIN] = 1;
    t.c_cc[cc::VTIME] = 0;
    check(bu_sys::set_terminal_attributes(stdin.as_fd(), TCSAFLUSH, &t))?;
    let current = current_speed(&t);
    if !setup.serial && setup.speeds.is_empty() && local.is_none() && !has(parsed, "flow-control") {
        return Ok(current);
    }
    let keep = has(parsed, "keep-baud") || setup.speeds.is_empty();
    let speed = current
        .filter(|_| keep)
        .or(setup.speeds.first().copied())
        .unwrap_or(9600);
    if !has(parsed, "noreset") {
        t.c_cflag =
            t.c_cflag & (flag::CLOCAL | flag::CBAUD) | flag::CS8 | flag::HUPCL | flag::CREAD;
    }
    set_speed(&mut t, speed);
    match local {
        Some(true) => t.c_cflag |= flag::CLOCAL,
        Some(false) => t.c_cflag &= !flag::CLOCAL,
        None => {}
    }
    if has(parsed, "flow-control") {
        t.c_cflag |= flag::CRTSCTS;
    }
    check(bu_sys::set_terminal_attributes(stdin.as_fd(), TCSANOW, &t))?;
    Ok(Some(speed))
}
/// The line's speed, when it is one of `SPEEDS`.
fn current_speed(t: &Termios) -> Option<u32> {
    if flag::CBAUD == 0 {
        return SPEEDS.iter().find(|s| s.0 == t.c_ospeed).map(|s| s.0);
    }
    SPEEDS
        .iter()
        .find(|s| s.1 == t.c_cflag & flag::CBAUD)
        .map(|s| s.0)
}
fn set_speed(t: &mut Termios, speed: u32) {
    if let Some(code) = code(speed) {
        t.c_cflag = t.c_cflag & !flag::CBAUD | code & flag::CBAUD;
        (t.c_ispeed, t.c_ospeed) = (speed, speed);
    }
}
fn change(edit: impl FnOnce(&mut Termios)) -> Result<(), Stop> {
    let stdin = std::io::stdin();
    let failed = |e: std::io::Error| Stop::Failed(format!("terminal: {e}"));
    let mut t = bu_sys::terminal_attributes(stdin.as_fd()).map_err(failed)?;
    edit(&mut t);
    bu_sys::set_terminal_attributes(stdin.as_fd(), TCSADRAIN, &t).map_err(failed)
}

/// The issue text with the newline that agetty(8) puts before it on the line.
/// The reference writes that newline unless --nonewline, even when there is
/// no issue text to show.
fn screen_text(parsed: &Parsed, tty: &[u8], baud: Option<u32>) -> Vec<u8> {
    let newline: &[u8] = if has(parsed, "nonewline") { b"" } else { b"\n" };
    [newline, &issue_text(parsed, tty, baud)].concat()
}

/// The expanded issue text alone, as --show-issue prints it; empty with
/// --noissue.
fn issue_text(parsed: &Parsed, tty: &[u8], baud: Option<u32>) -> Vec<u8> {
    if has(parsed, "noissue") {
        return Vec::new();
    }
    let text: Vec<u8> = match value(parsed, "issue-file") {
        Some(list) => bytes(list)
            .split(|&b| b == b':')
            .filter(|path| !path.is_empty())
            .flat_map(|path| issue::files(Path::new(OsStr::from_bytes(path)), ".issue"))
            .collect(),
        None => issue::sources()
            .iter()
            .flat_map(|path| issue::files(path, ".issue"))
            .collect(),
    };
    issue::expand(&text, &issue::Line { tty, baud })
}

struct Dialog<'a> {
    parsed: &'a Parsed<'a>,
    setup: &'a Setup<'a>,
    input: &'a Input<'a>,
    logs: &'a mut Logs,
}
impl Dialog<'_> {
    fn set(&self, option: &str) -> bool {
        has(self.parsed, option)
    }
    /// Print the opening and read the name, unless login is to ask for it.
    fn ask(mut self, speed: &mut Option<u32>) -> Result<Option<Vec<u8>>, Stop> {
        if let Some(text) = value(self.parsed, "init-string") {
            self.input.print(&octal(bytes(text)));
        }
        if self.set("extract-baud") {
            self.modem(speed)?;
        }
        if self.set("wait-cr") {
            while !matches!(self.input.byte()?, b'\n' | b'\r') {}
        }
        self.wait_for_program()?;
        let config = Config::load(&["etc/login.defs"]);
        let plain = self.set("nohostname") || config.yes("LOGIN_PLAIN_PROMPT", false);
        let prompt = issue::prompt(!plain, self.set("long-hostname"));
        let clear: &[u8] = if self.set("noclear") {
            b""
        } else {
            &FIRST_PROMPT[..FIRST_PROMPT.len() - PROMPT.len()]
        };
        let mut screen = clear.to_vec();
        screen.extend(screen_text(self.parsed, self.setup.line, *speed));
        let user = value(self.parsed, "autologin").map(|user| bytes(user).to_vec());
        if self.set("login-pause") {
            screen.extend(b"[press ENTER to login]");
            self.input.print(&screen);
            self.input.byte()?;
            screen = b"\n".to_vec();
        }
        if user.is_some() || self.set("skip-login") {
            // With no name to read, the line ends here, where a typed name's
            // Enter would have ended it.
            if self.set("skip-login") {
                screen.push(b'\n');
            }
            self.input.print(&screen);
            return Ok(user);
        }
        screen.extend(&prompt);
        self.name(&prompt, screen, speed).map(Some)
    }

    /// An empty name refreshes the prompt on this same terminal session.
    /// Exiting would make the respawn revoke and flush a name typed behind it.
    fn name(
        &mut self,
        prompt: &[u8],
        mut screen: Vec<u8>,
        speed: &mut Option<u32>,
    ) -> Result<Vec<u8>, Stop> {
        let again = [b"\n", prompt].concat();
        let mut logged = prompt;
        // The terminal edits the line, except where this program has to see
        // each byte as it was sent.
        let raw = self.setup.serial
            || ["erase-chars", "kill-chars", "detect-case"]
                .iter()
                .any(|option| self.set(option));
        if raw {
            change(|t| t.c_lflag &= !(lflag::ICANON | lflag::ECHO))?;
        }
        let mut seen = Seen::default();
        let name = loop {
            self.logs.output(logged).map_err(Stop::Failed)?;
            self.input.print(&screen);
            let Some(name) = self.typed(raw, &mut seen)? else {
                // A BREAK, or a NUL, asks for the next speed.
                if let Some(next) = next_speed(&self.setup.speeds, *speed) {
                    change(|t| set_speed(t, next))?;
                    *speed = Some(next);
                }
                screen = again.clone();
                logged = &again;
                continue;
            };
            if !name.is_empty() {
                break name;
            }
            screen = again.clone();
            logged = &again;
        };
        if raw {
            let parity = self.setup.serial && !self.set("8bits");
            change(|t| {
                t.c_lflag |= lflag::ICANON | lflag::ECHO;
                if parity && seen.even != seen.odd {
                    let odd = if seen.odd { flag::PARODD } else { 0 };
                    t.c_cflag = t.c_cflag & !flag::CSIZE | flag::CS7 | flag::PARENB | odd;
                }
                if seen.capitals {
                    t.c_iflag |= flag::IUCLC;
                    t.c_oflag |= flag::OLCUC;
                    t.c_lflag |= flag::XCASE;
                }
            })?;
        }
        Ok(name)
    }

    /// Read one line. A NUL ends it without a name. On a line that the kernel
    /// edits, it handles the erase and kill characters itself.
    fn typed(&self, raw: bool, seen: &mut Seen) -> Result<Option<Vec<u8>>, Stop> {
        let option = |name| value(self.parsed, name).map(bytes).unwrap_or_default();
        let (erase, kill) = (option("erase-chars"), option("kill-chars"));
        let parity = self.setup.serial && !self.set("8bits");
        let echo = |text: &[u8]| {
            if raw {
                self.input.print(text);
            }
        };
        let mut name = Vec::new();
        loop {
            let sent = self.input.byte()?;
            let byte = if parity { sent & 0x7f } else { sent };
            if sent != byte {
                *if sent.count_ones() % 2 == 0 {
                    &mut seen.even
                } else {
                    &mut seen.odd
                } = true;
            }
            match byte {
                b'\n' | b'\r' => {
                    echo(b"\n");
                    break;
                }
                0 => return Ok(None),
                4 if raw && name.is_empty() => return Err(Stop::End),
                8 | 0x7f => rub_out(&mut name, 1, echo),
                0x15 => rub_out(&mut name, usize::MAX, echo),
                _ if erase.contains(&byte) => rub_out(&mut name, 1, echo),
                _ if kill.contains(&byte) => rub_out(&mut name, usize::MAX, echo),
                // Only a name that login accepts. A leading dash is refused.
                _ if name.len() == NAME_LIMIT
                    || byte == b'-' && name.is_empty()
                    || !byte.is_ascii_alphanumeric() && !b"_-.".contains(&byte) =>
                {
                    return Err(Stop::Failed("invalid login name".into()));
                }
                _ => {
                    echo(&[byte]);
                    name.push(byte);
                }
            }
        }
        if self.set("detect-case") && capitals(&name) {
            seen.capitals = true;
            name.make_ascii_lowercase();
        }
        Ok(Some(name))
    }

    /// agetty(8): the digits of a modem's status message are the speed.
    fn modem(&self, speed: &mut Option<u32>) -> Result<(), Stop> {
        let mut digits = Vec::new();
        loop {
            match self.input.byte()? {
                byte if byte.is_ascii_digit() && digits.len() < 8 => digits.push(byte),
                _ if digits.is_empty() => continue,
                _ => break,
            }
        }
        let found = decimal(OsStr::from_bytes(&digits))
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| code(*n).is_some());
        if let Some(found) = found {
            change(|t| set_speed(t, found))?;
            *speed = Some(found);
        }
        Ok(())
    }

    /// Without a login program a prompt would only lead to an error.
    fn wait_for_program(&self) -> Result<(), Stop> {
        let program = value(self.parsed, "login-program").unwrap_or(OsStr::new("/bin/login"));
        let ready = || {
            std::fs::metadata(program)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let message = value(self.parsed, "nologin-message").map_or(
            &b"Login is currently unavailable. Press any key to check again."[..],
            bytes,
        );
        while !self.set("chroot") && !ready() {
            self.input.print(message);
            self.input.byte()?;
            self.input.print(b"\n");
        }
        Ok(())
    }
}

fn rub_out(name: &mut Vec<u8>, count: usize, echo: impl Fn(&[u8])) {
    for _ in 0..count.min(name.len()) {
        name.pop();
        echo(b"\x08 \x08");
    }
}
fn capitals(name: &[u8]) -> bool {
    name.iter().any(u8::is_ascii_uppercase) && !name.iter().any(u8::is_ascii_lowercase)
}
/// The speeds form a ring.
fn next_speed(speeds: &[u32], current: Option<u32>) -> Option<u32> {
    let at = speeds.iter().position(|&s| Some(s) == current);
    speeds
        .get(at.map_or(0, |at| (at + 1) % speeds.len()))
        .copied()
}
/// `\NNN` is a byte in octal.
fn octal(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((&byte, after)) = rest.split_first() {
        let digits = after
            .iter()
            .take(3)
            .take_while(|b| (b'0'..=b'7').contains(b))
            .count();
        if byte == b'\\' && digits > 0 {
            let number = after[..digits]
                .iter()
                .fold(0u32, |n, b| n * 8 + u32::from(b - b'0'));
            out.push(number as u8);
            rest = &after[digits..];
        } else {
            out.push(byte);
            rest = after;
        }
    }
    out
}

/// login's arguments. A name is one word after `--`, so login does not read
/// it as an option.
fn login_arguments(parsed: &Parsed, name: Option<&[u8]>) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    if has(parsed, "remote") {
        if let Some(host) = value(parsed, "host") {
            args.extend(["-h".into(), host.to_owned()]);
        }
        if has(parsed, "nohostname") {
            args.push("-H".into());
        }
    }
    let mut placed = false;
    for word in value(parsed, "login-options")
        .map(bytes)
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty())
    {
        let mut out = Vec::new();
        let mut rest = word;
        while let Some(at) = rest.windows(2).position(|pair| pair == b"\\u") {
            out.extend_from_slice(&rest[..at]);
            out.extend_from_slice(name.unwrap_or_default());
            rest = &rest[at + 2..];
            placed = true;
        }
        out.extend_from_slice(rest);
        args.push(OsString::from_vec(out));
    }
    if has(parsed, "autologin") && !placed {
        args.push("-f".into());
    }
    if let Some(name) = name.filter(|_| !placed) {
        args.extend(["--".into(), OsStr::from_bytes(name).to_owned()]);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_name_is_never_an_option_of_login() {
        let login = |args: &[&str], name: Option<&[u8]>| {
            let args = words(args);
            let parsed = bu_opt::getopt_native(SPECS, &args).unwrap();
            login_arguments(&parsed, name)
        };
        assert_eq!(login(&[], Some(b"ua")), words(&["--", "ua"]));
        assert_eq!(
            login(&["-a", "ua"], Some(b"ua")),
            words(&["-f", "--", "ua"])
        );
        assert_eq!(
            login(&["-o", "-p -- x\\u", "-E", "-H", "h"], Some(b"ua")),
            words(&["-h", "h", "-p", "--", "xua"])
        );
        assert_eq!(login(&["-E", "--nohostname"], None), words(&["-H"]));
    }

    #[test]
    fn a_line_stays_under_dev() {
        let read = |args: &[&str]| {
            let args = words(args);
            let args: Vec<&OsStr> = args.iter().map(|a| a.as_os_str()).collect();
            arguments("agetty", &args)
                .map(|s| (s.line.to_vec(), s.speeds, s.term.map(OsStr::to_owned)))
        };
        let want = (b"ttyS1".to_vec(), vec![9600, 1200], Some("vt100".into()));
        assert_eq!(read(&["9600,1200", "ttyS1", "vt100"]), Ok(want.clone()));
        assert_eq!(read(&["/dev/ttyS1", "9600,1200", "vt100"]), Ok(want));
        assert_eq!(read(&["tty1", "linux"]).unwrap().2, Some("linux".into()));
        for bad in [
            &[][..],
            &["../etc/passwd"],
            &["/etc/passwd"],
            &["tty1", "9601"],
            &["9600"],
        ] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn init_strings_and_speeds() {
        assert_eq!(octal(b"AT\\015\\9\\0x\\"), b"AT\r\\9\0x\\");
        assert_eq!(next_speed(&[9600, 1200], Some(1200)), Some(9600));
        assert_eq!(next_speed(&[9600, 1200], Some(300)), Some(9600));
        assert_eq!(next_speed(&[], Some(300)), None);
        assert!(capitals(b"UA1") && !capitals(b"Ua") && !capitals(b"12"));
    }
}
