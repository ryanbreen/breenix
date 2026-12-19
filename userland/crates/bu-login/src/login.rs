//! login: authenticate an account on a terminal and start its shell
//! (`docs/users/design.md`, section 3). Refusals wait the same time and
//! print the same line. The authentication log and btmp record the reason.
use super::{
    complain,
    config::Config,
    has,
    input::{self, Held, Input, Stop},
    issue::{self, files},
    launch::{self, Session, Start},
    log, parse, renew, root, su, value,
};
use bu_opt::{Arg, Spec};
use bu_sys::signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
use bu_utmp::{
    session::{Origin, Store},
    LastLogin,
};
use libbreenix::{
    accounts::{
        parse::PasswordAge,
        session::{self, LoginDefs, Status},
        Account,
    },
    termios,
    types::Fd,
};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    net::IpAddr,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

const HELP: &str = "\
Usage: login [-p] [-s SHELL] [-h HOST] [-H] [[-f] USER]
Start a session on this terminal. Only root may run login.

  -p                   keep the environment
  -f                   do not ask for a password
  -h HOST              record HOST as where the user comes from
  -H                   leave the host name out of the login prompt
  -s, --shell=SHELL    run SHELL instead of the one in the account
      --help           show this help and exit
  -V, --version        show version information and exit

USER is a login name or a user ID. The items login reads from
/etc/login.defs are in login(1).
";
const SPECS: &[Spec] = &[
    Spec::short_only("preserve", 'p'),
    Spec::short_only("force", 'f'),
    Spec::new("", Some('h'), Arg::Required),
    Spec::short_only("no-host", 'H'),
    Spec::new("shell", Some('s'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const NAME: &str = "login";
/// The longest name login asks for. An account's is at most 32 bytes.
const NAME_LIMIT: usize = 256;

pub fn main(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match parse(NAME, version, HELP, SPECS, &args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let fail = |why: &str| {
        complain(NAME, &[why.as_bytes()]);
        ExitCode::FAILURE
    };
    if (session::real_uid(), bu_sys::user_ids().1) != (0, 0) {
        return fail("only root may run login");
    }
    let Some(tty) = session::terminal_name(0) else {
        return fail("standard input is not a terminal");
    };
    let host = value(&parsed, "").unwrap_or_default();
    let login = Login {
        console: tty == "console" || tty.starts_with("tty"),
        origin: Origin {
            line: tty.as_bytes(),
            host: host.as_bytes(),
            address: address(host),
        },
        tty: &tty,
        defs: LoginDefs::read(root()),
        config: Config::load(&["etc/login.defs"]),
        preserve: has(&parsed, "preserve"),
        shell: value(&parsed, "shell"),
        plain: has(&parsed, "no-host"),
    };
    let name = parsed.operands.first().map(|name| name.as_bytes().to_vec());
    match login.run(name, has(&parsed, "force")) {
        Ok(status) => status.into(),
        Err(why) => fail(&why),
    }
}

fn address(host: &OsStr) -> [u8; 16] {
    let mut bytes = [0; 16];
    match host.to_str().and_then(|host| host.parse().ok()) {
        Some(IpAddr::V4(ip)) => bytes[..4].copy_from_slice(&ip.octets()),
        Some(IpAddr::V6(ip)) => bytes = ip.octets(),
        None => {}
    }
    bytes
}

struct Login<'a> {
    tty: &'a str,
    /// The console or a virtual terminal, where the kernel reports which
    /// input was accepted.
    console: bool,
    origin: Origin<'a>,
    defs: LoginDefs,
    config: Config,
    preserve: bool,
    shell: Option<&'a OsStr>,
    plain: bool,
}

impl Login<'_> {
    fn run(&self, mut name: Option<Vec<u8>>, force: bool) -> Result<u8, String> {
        let text = |e: io::Error| e.to_string();
        let limit = Duration::from_secs(self.config.number("LOGIN_TIMEOUT", 60).min(86400));
        let stdin = io::stdin();
        let signals = [SIGHUP, SIGTERM];
        // One deadline covers the attempts together.
        let deadline = (!limit.is_zero()).then(|| Instant::now() + limit);
        let input = Input::new(stdin.as_fd(), deadline, &signals);
        let ignored = Held::set(&[SIGINT, SIGQUIT, SIGTSTP], Sigaction::ignore()).map_err(text)?;
        let ending = input.catch().map_err(text)?;
        let stopped = |stop: Stop| match stop {
            Stop::Signal(sig) => input::die(sig),
            Stop::Failed(why) => Err(why),
            Stop::End => Ok(0),
            Stop::Timeout => {
                input.print(
                    format!("\nLogin timed out after {} seconds\n", limit.as_secs()).as_bytes(),
                );
                Ok(0)
            }
        };
        let retries = self.config.number("LOGIN_RETRIES", 3).max(1);
        for attempt in 1.. {
            let asked = match name.take() {
                Some(name) => name,
                None => match self.ask(&input) {
                    Ok(name) => name,
                    Err(stop) => return stopped(stop),
                },
            };
            let (account, shown) = find(&asked);
            let answer = match self.attempt(&input, account, &shown, force) {
                Ok(answer) => answer,
                Err(stop) => return stopped(stop),
            };
            match answer {
                Ok(status) => {
                    drop((ignored, ending));
                    return Ok(self.start(&status.entry.account));
                }
                Err(known) => {
                    input.print(b"Login incorrect\n");
                    if force || attempt >= retries {
                        return Ok(0);
                    }
                    input.print(b"\n");
                    if known && self.config.yes("LOGIN_KEEP_USERNAME", false) {
                        name = Some(asked);
                    }
                }
            }
        }
        Ok(0)
    }

    fn ask(&self, input: &Input<'_>) -> Result<Vec<u8>, Stop> {
        let plain = self.plain || self.config.yes("LOGIN_PLAIN_PROMPT", false);
        loop {
            input.print(&issue::prompt(!plain, false));
            let name = input.line(NAME_LIMIT)?;
            let name = name.trim_ascii();
            if !name.is_empty() {
                return Ok(name.to_vec());
            }
        }
    }

    /// One authentication. The inner error says whether the name exists, for
    /// this program only: the user sees the same answer either way.
    fn attempt(
        &self,
        input: &Input<'_>,
        found: Result<Status, String>,
        shown: &str,
        force: bool,
    ) -> Result<Result<Status, bool>, Stop> {
        let failed = |why: String| Stop::Failed(why);
        let known = found.is_ok();
        let mut secret = None;
        let checked = if force {
            found.and_then(|status| {
                if status.expired {
                    return Err("account expired".into());
                }
                Ok(status)
            })
        } else {
            let typed = input.secret(b"Password: ")?;
            let checked = su::check(found, &typed);
            secret = Some(typed);
            checked
        };
        let checked = checked.and_then(|status| {
            let uid = status.entry.account.uid;
            if uid == 0 && !session::root_may_log_in(&self.defs, self.tty) {
                return Err("root-login".into());
            }
            match files(&root().join("etc/nologin"), "") {
                message if uid != 0 && root().join("etc/nologin").exists() => {
                    input.print(&message);
                    Err("nologin".into())
                }
                _ => Ok(status),
            }
        });
        let status = match checked {
            Ok(status) => status,
            Err(why) => {
                drop(secret);
                self.refuse(shown, known, &why.replace(' ', "-"));
                self.proof(1).map_err(failed)?;
                self.defs.fail_wait();
                return Ok(Err(known));
            }
        };
        if let (PasswordAge::ChangeRequired, Some(secret)) = (status.age, &secret) {
            input.print(b"The password has expired. Choose a new one.\n");
            renew(input, &status.entry.account, secret)?;
        }
        Ok(Ok(status))
    }

    /// Records go out before the delay, so hanging up does not hide a guess.
    fn refuse(&self, name: &str, known: bool, why: &str) {
        if let Err(why) = log(NAME, name, name, self.tty, Some(why), "") {
            complain(NAME, &[b"auth log: ", why.as_bytes()]);
        }
        // login.defs(5): an unknown name may be a password typed too early.
        let shown = if known || self.config.yes("LOG_UNKFAIL_ENAB", false) {
            name
        } else {
            "UNKNOWN"
        };
        self.warn(
            "btmp",
            Store(root()).refused(&self.origin, std::process::id(), shown.as_bytes()),
        );
    }
    /// A record that cannot be written does not lock anyone out.
    fn warn<T>(&self, file: &str, result: io::Result<T>) -> Option<T> {
        result
            .map_err(|e| {
                let reason = bu_diag::file_error(&e);
                complain(NAME, &[file.as_bytes(), b": ", reason.as_bytes()]);
            })
            .ok()
    }
    fn proof(&self, action: i32) -> Result<(), String> {
        if self.console {
            termios::console_input_proof(Fd::STDIN, action).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn start(&self, account: &Account) -> u8 {
        let fail = |why: String| {
            complain(NAME, &[why.as_bytes()]);
            1
        };
        // The console report, the records, and the terminal are root's.
        if let Err(why) = self.proof(2) {
            return fail(why);
        }
        if let Err(why) = log(NAME, &account.name, &account.name, self.tty, None, "") {
            complain(NAME, &[b"auth log: ", why.as_bytes()]);
        }
        let store = Store(root());
        let started = store.started(&self.origin, std::process::id(), account.name.as_bytes());
        self.warn("login records", started);
        let last = (u64::from(account.uid) <= self.config.number("LASTLOG_UID_MAX", u64::MAX))
            .then(|| self.warn("lastlog", store.last_login(&self.origin, account.uid)))
            .flatten();
        if let Err(why) = session::grant_terminal(0, account) {
            return fail(why);
        }
        let safe = self.config.value("LOGIN_ENV_SAFELIST").unwrap_or_default();
        let env = launch::login_env(account, &self.config, Some("breenix"), |key| {
            self.preserve
                || key == "COLORTERM"
                || key == "NO_COLOR"
                || safe
                    .split(|&b| b == b',')
                    .any(|name| name == key.as_bytes())
        });
        let file = self
            .shell
            .map_or_else(|| account.shell.clone().into(), OsStr::to_owned);
        let greet = || self.greet(account, last.as_ref());
        Start {
            name: NAME,
            account,
            umask: self.defs.umask,
            limits: &[],
            enter_home: true,
            env,
            arg0: launch::arg0(&file, true),
            file,
            args: Vec::new(),
            greet: Some(&greet),
        }
        .run(Session::Same)
    }

    /// The last login and the message of the day, read with the account's
    /// rights.
    fn greet(&self, account: &Account, last: Option<&LastLogin>) {
        if self.hushed(account) {
            return;
        }
        let mut out = Vec::new();
        if let Some(last) = last.filter(|last| last.seconds != 0) {
            let when = bu_utmp::date(&bu_utmp::zone(), last.seconds, "%a %b %e %H:%M:%S");
            out.extend_from_slice(format!("Last login: {when}").as_bytes());
            for (word, field) in [(&b" from "[..], &last.host), (b" on ", &last.line)] {
                if !field.is_empty() {
                    out.extend_from_slice(word);
                    out.extend(field.iter().filter(|b| !b.is_ascii_control()));
                    break;
                }
            }
            out.push(b'\n');
        }
        let list = self
            .config
            .value("MOTD_FILE")
            .unwrap_or(b"/usr/share/misc/motd:/run/motd:/etc/motd");
        for path in list.split(|&b| b == b':').filter(|path| !path.is_empty()) {
            let path = root().join(OsStr::from_bytes(path));
            out.extend(files(&path, ".motd"));
            if path.exists() && self.config.yes("MOTD_FIRSTONLY", false) {
                break;
            }
        }
        let _ = io::stdout().lock().write_all(&out);
    }
    fn hushed(&self, account: &Account) -> bool {
        // An absolute file names the quiet accounts or shells. An empty file
        // makes each login quiet.
        let listed = |path: &Path| {
            let Ok(text) = super::database(path) else {
                return false;
            };
            text.is_empty()
                || text
                    .split(|&b| b == b'\n')
                    .any(|line| line == account.name.as_bytes() || line == account.shell.as_bytes())
        };
        let home = |file: &Path| Path::new(&account.home).join(file).exists();
        match self.config.value("HUSHLOGIN_FILE") {
            Some(b"") => false,
            Some(file) => {
                let file = Path::new(OsStr::from_bytes(file));
                if file.is_absolute() {
                    listed(file)
                } else {
                    home(file)
                }
            }
            None => {
                let global = Path::new("/etc/hushlogins");
                if global.exists() {
                    listed(global)
                } else {
                    home(Path::new(".hushlogin"))
                }
            }
        }
    }
}

/// An account by login name or by user ID, and the name to log.
fn find(asked: &[u8]) -> (Result<Status, String>, String) {
    let Ok(name) = std::str::from_utf8(asked) else {
        let shown = String::from_utf8_lossy(asked).into_owned();
        return (Err("unknown or malformed account".into()), shown);
    };
    let found = session::inspect(root(), name);
    if found.is_err() {
        let by_id = super::decimal(OsStr::new(name))
            .and_then(|id| u32::try_from(id).ok())
            .and_then(|id| session::account_by_uid(root(), id));
        if let Some(account) = by_id {
            return (session::inspect(root(), &account.name), account.name);
        }
    }
    (found, name.to_owned())
}
