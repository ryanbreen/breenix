//! vlock: lock a terminal, or with -a the whole console, until its user's or
//! root's password is typed.
//!
//! vlock has no privileges of its own. Run by root it checks the password
//! itself. Run by anyone else it has su ask for that user's password, so a
//! locker does not read the shadow file. Only root may stop console switching.
use super::{
    complain, database, decimal, has,
    input::{self, Held, Input, Modes, Stop},
    log, parse, quoted, root,
    session::{self, Entry, LoginDefs},
    value,
};
use bu_accounts as accounts;
use bu_opt::{Arg, Spec};
use bu_sys::{
    accounts::session::console as vt,
    signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP},
    terminal::{lflag, O_NOCTTY, TCSAFLUSH},
};
use bu_utmp::session::{Origin, Store};
use std::{
    ffi::OsString,
    fs::File,
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::Path,
    process::{Command, ExitCode},
    time::{Duration, Instant},
};

/// A virtual console, opened so that it does not become this process's
/// controlling terminal.
fn open_console(path: impl AsRef<Path>) -> std::io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY)
        .open(path)
}

const NAME: &str = "vlock";
const HELP: &str = "\
Usage: vlock [-acns] [-t SECONDS]
Lock this terminal until its user's password is typed.

  -c, --current            lock this terminal only (the default)
  -a, --all                also stop switching between virtual consoles
                             (root only)
  -n, --new                like -a, on an unused virtual console
  -s, --disable-sysrq      accepted with -a; Breenix has no SysRq keys
  -t, --timeout=SECONDS    accepted; there are no screen savers to start
  -h, --help               show this help and exit
  -v, --version            show version information and exit

When root runs vlock, $USER names the user, and root's password also unlocks.
$VLOCK_MESSAGE, or $VLOCK_ALL_MESSAGE and $VLOCK_CURRENT_MESSAGE, replace the
message. $VLOCK_PROMPT_TIMEOUT limits the time to type a password.
";
const SPECS: &[Spec] = &[
    Spec::new("current", Some('c'), Arg::Flag),
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("new", Some('n'), Arg::Flag),
    Spec::new("disable-sysrq", Some('s'), Arg::Flag),
    Spec::new("timeout", Some('t'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];
const CURRENT: &str = "This terminal is locked.";
const ALL: &str = "The console is locked, and switching to another one is off.";

pub fn main(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match parse(NAME, version, HELP, SPECS, &args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    match run(&parsed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            complain(NAME, &[&why]);
            ExitCode::FAILURE
        }
    }
}

/// Who can unlock.
enum Keys {
    /// Root checks these entries itself.
    Entries(String, Vec<Entry>),
    /// su checks this user's password.
    Su(String),
}
impl Keys {
    fn find() -> Result<Self, String> {
        let uid = session::real_uid();
        if uid != 0 {
            let name = user_name(uid)
                .map_err(|e| format!("/etc/passwd: {}", bu_diag::file_error(&e)))?
                .ok_or("no account has this user ID")?;
            return Ok(Self::Su(name));
        }
        let user = std::env::var("USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "root".into());
        let mut names = vec![user.as_str(), "root"];
        names.dedup();
        let mut entries = Vec::new();
        for name in names {
            let status = session::inspect(root(), name).map_err(|why| format!("{name}: {why}"))?;
            if !status.entry.password_locked() {
                entries.push(status.entry);
            }
        }
        if entries.is_empty() {
            return Err("no password could unlock this terminal".into());
        }
        Ok(Self::Entries(user, entries))
    }
}

/// Read only /etc/passwd: the caller may not read the shadow file.
fn user_name(uid: u32) -> std::io::Result<Option<String>> {
    Ok(database(&root().join("etc/passwd"))?
        .split(|&b| b == b'\n')
        .filter_map(accounts::parse::Passwd::parse)
        .find(|entry| entry.uid == uid)
        .and_then(|entry| String::from_utf8(entry.fields[0].to_vec()).ok()))
}

fn run(parsed: &bu_opt::Parsed) -> Result<(), Vec<u8>> {
    if let Some(plugin) = parsed.operands.first() {
        return Err(quoted("plugins are not supported", plugin.as_bytes()));
    }
    if let Some(text) = value(parsed, "timeout") {
        decimal(text).ok_or_else(|| quoted("invalid timeout argument", text.as_bytes()))?;
    }
    let new = has(parsed, "new");
    let all = has(parsed, "all") || new;
    if has(parsed, "disable-sysrq") && !all {
        return Err("--disable-sysrq needs --all".into());
    }
    // Both refusals come before the account files are read.
    if all && session::real_uid() != 0 {
        return Err("only root can stop console switching".into());
    }
    if !bu_sys::isatty(std::io::stdin().as_fd()) {
        return Err("standard input is not a terminal".into());
    }
    let keys = Keys::find()?;
    let mut terminal = File::from(
        std::io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| e.to_string())?,
    );
    let mut console = None;
    if all {
        let number =
            session::stdin_terminal().and_then(|name| name.strip_prefix("tty")?.parse().ok());
        let locked = Console::lock(&terminal, number, new)?;
        terminal = locked.terminal.try_clone().map_err(|e| e.to_string())?;
        console = Some(locked);
    }
    let own = if all {
        "VLOCK_ALL_MESSAGE"
    } else {
        "VLOCK_CURRENT_MESSAGE"
    };
    let message = std::env::var_os("VLOCK_MESSAGE")
        .or_else(|| std::env::var_os(own))
        .unwrap_or_else(|| if all { ALL } else { CURRENT }.into());
    let result = match keys {
        Keys::Entries(user, entries) => wait(&terminal, message.as_bytes(), &user, &entries),
        Keys::Su(user) => wait_su(&terminal, message.as_bytes(), &user).map(|()| None),
    };
    drop(console);
    // Only now, with switching allowed again, follow a fatal signal.
    if let Some(sig) = result? {
        input::die(sig);
    }
    Ok(())
}

/// The console with switching off. Dropping this allows it again.
struct Console {
    terminal: File,
    /// The terminal to go back to, and the one to give up.
    back: Option<(u8, u8)>,
}
impl Console {
    fn lock(current: &File, number: Option<u8>, new: bool) -> Result<Self, String> {
        let text = |e: std::io::Error| bu_diag::file_error(&e);
        let number = number.ok_or("this terminal is not a virtual console")?;
        let mut target = number;
        let mut console = Self {
            terminal: current.try_clone().map_err(text)?,
            back: None,
        };
        if new {
            target = vt::free(current)
                .map_err(text)?
                .ok_or("no unused virtual console")?;
            console.terminal = open_console(format!("/dev/tty{target}")).map_err(text)?;
            console.back = Some((number, target));
            vt::switch(&console.terminal, target).map_err(text)?;
        }
        vt::lock_switch(&console.terminal, true).map_err(text)?;
        // A switch just before the lock would hide the prompt for good.
        let (shown, _) = vt::state(&console.terminal).map_err(text)?;
        if shown != target {
            return Err("this virtual console is not on the screen".into());
        }
        Ok(console)
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        let _ = vt::lock_switch(&self.terminal, false);
        if let Some((old, new)) = self.back {
            let _ = vt::switch(&self.terminal, old);
            if let Ok(control) = open_console(format!("/dev/tty{old}")) {
                self.terminal = control;
                let _ = vt::release(&self.terminal, new);
            }
        }
    }
}

/// Wait for a password that matches. The result is a signal that ended the
/// wait instead.
fn wait(
    terminal: &File,
    message: &[u8],
    user: &str,
    entries: &[Entry],
) -> Result<Option<i32>, String> {
    let text = |e: std::io::Error| e.to_string();
    let signals = [SIGHUP, SIGTERM];
    let mut input = Input::new(terminal.as_fd(), None, &signals);
    let _ignored = Held::set(&[SIGINT, SIGQUIT, SIGTSTP], Sigaction::ignore()).map_err(text)?;
    let _ending = input.catch().map_err(text)?;
    let defs = LoginDefs::read(root());
    let limit = std::env::var("VLOCK_PROMPT_TIMEOUT")
        .ok()
        .and_then(|text| text.parse().ok())
        .filter(|&n| n > 0)
        .map(Duration::from_secs);
    let tty = session::stdin_terminal().unwrap_or_else(|| "-".into());
    let _modes = match Modes::change(input.fd, TCSAFLUSH, |t| {
        t.c_lflag &= !(lflag::ISIG | lflag::ECHO | lflag::ECHONL);
    }) {
        Ok(modes) => modes,
        Err(Stop::Failed(why)) => return Err(why),
        Err(_) => return Ok(None),
    };
    loop {
        input.print(message);
        input.print(b"\nPress Enter to unlock it.\n");
        input.deadline = None;
        let typed = loop {
            match input.byte() {
                Ok(b'\n' | b'\r') => {
                    input.deadline = limit.map(|limit| Instant::now() + limit);
                    break input.secret(format!("{user}'s password: ").as_bytes());
                }
                Ok(_) => {}
                Err(stop) => break Err(stop),
            }
        };
        match typed {
            Ok(secret) => {
                if entries.iter().any(|entry| entry.secret_matches(&secret.0)) {
                    let _ = log(NAME, user, user, &tty, None, "unlock");
                    return Ok(None);
                }
                drop(secret);
                let _ = log(NAME, user, user, &tty, Some("password"), "unlock");
                let origin = Origin::local(tty.as_bytes());
                let _ = Store(root()).refused(&origin, std::process::id(), user.as_bytes());
            }
            Err(Stop::Signal(sig)) => return Ok(Some(sig)),
            Err(Stop::Timeout) => continue,
            // Control-D ends a read and leaves the lock on. With the terminal
            // gone, the lock is over.
            Err(Stop::End | Stop::Failed(_)) if !bu_sys::isatty(input.fd) => {
                return Ok(Some(SIGHUP));
            }
            Err(_) => {}
        }
        defs.fail_wait();
        input.print(b"That did not unlock it.\n\n");
    }
}

/// su asks for the password, checks it, records a refusal, and waits.
fn wait_su(terminal: &File, message: &[u8], user: &str) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    let input = Input::new(terminal.as_fd(), None, &[]);
    let _ignored = Held::set(&[SIGINT, SIGQUIT, SIGTSTP], Sigaction::ignore()).map_err(text)?;
    loop {
        input.print(message);
        input.print(b"\nPress Enter to unlock it.\n");
        match input.line(usize::MAX) {
            Ok(_) => {}
            Err(_) if !bu_sys::isatty(std::io::stdin().as_fd()) => return Ok(()),
            Err(_) => {
                // Control-D. Do not spin if the terminal keeps ending reads.
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        }
        let status = Command::new("/bin/su")
            .args(["-s", "/bin/true", "--", user])
            .status()
            .map_err(|e| format!("/bin/su: {}", bu_diag::file_error(&e)))?;
        if status.success() {
            return Ok(());
        }
    }
}
