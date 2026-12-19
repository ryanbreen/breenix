//! su and runuser: run a shell or a command as another account. su is
//! installed set-user-ID root, so everything before the identity change treats
//! the arguments, the environment, the limits, and the signals as hostile.
use super::{
    complain,
    config::Config,
    decoy, has,
    input::{self, Held, Input, Stop},
    launch::{self, Env, Session, Start},
    log, parse, renew, root, value,
};
use bu_opt::{Arg, Parsed, Spec};
use bu_sys::{
    shell::{self, Limit},
    signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP},
};
use bu_utmp::session::{Origin, Store};
use libbreenix::accounts::{
    parse::PasswordAge,
    session::{self, LoginDefs, Secret, Status},
    Account,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
};

const SU_HELP: &str = "\
Usage: su [OPTION]... [-] [USER [ARGUMENT]...]
Run a shell as USER, or as root when no USER is given.

  -, -l, --login               start a login shell with a fresh environment
  -c, --command=COMMAND        run COMMAND with the shell's -c option
      --session-command=COMMAND
                               like -c, but stay in the caller's session
  -s, --shell=SHELL            run SHELL instead of the one in the account
  -m, -p, --preserve-environment
                               keep HOME, SHELL, USER, LOGNAME, and PATH
  -w, --whitelist-environment=LIST
                               with --login, also keep these variables
                                 (names separated by commas)
  -f, --fast                   pass -f to the shell
  -g, --group=GROUP            use this primary group (root only)
  -G, --supp-group=GROUP       use this supplementary group (root only,
                                 repeatable)
  -P, --pty                    run on a new pseudoterminal
  -T, --no-pty                 do not create a pseudoterminal
  -h, --help                   show this help and exit
  -V, --version                show version information and exit

ARGUMENTs go to the shell. A caller other than root needs USER's password,
and only members of group wheel may become root.
";
const RUNUSER_HELP: &str = "\
Usage: runuser [OPTION]... -u USER [--] COMMAND [ARGUMENT]...
  or:  runuser [OPTION]... [-] [USER [ARGUMENT]...]
Run a command, or a shell, as USER without asking for a password.
Only root may use runuser.

  -u, --user=USER              run COMMAND directly, without a shell
  -, -l, --login               start a login shell with a fresh environment
  -c, --command=COMMAND        run COMMAND with the shell's -c option
      --session-command=COMMAND
                               like -c, but stay in the caller's session
  -s, --shell=SHELL            run SHELL instead of the one in the account
  -m, -p, --preserve-environment
                               keep HOME, SHELL, USER, LOGNAME, and PATH
  -w, --whitelist-environment=LIST
                               with --login, also keep these variables
                                 (names separated by commas)
  -f, --fast                   pass -f to the shell
  -g, --group=GROUP            use this primary group
  -G, --supp-group=GROUP       use this supplementary group (repeatable)
  -P, --pty                    run on a new pseudoterminal
  -T, --no-pty                 do not create a pseudoterminal
  -h, --help                   show this help and exit
  -V, --version                show version information and exit
";
const SPECS: &[Spec] = &[
    Spec::new("login", Some('l'), Arg::Flag),
    Spec::new("command", Some('c'), Arg::Required),
    Spec::new("session-command", None, Arg::Required),
    Spec::new("shell", Some('s'), Arg::Required),
    Spec::new("preserve-environment", Some('p'), Arg::Flag),
    Spec::short_only("preserve-environment", 'm'),
    Spec::new("whitelist-environment", Some('w'), Arg::Required),
    Spec::new("fast", Some('f'), Arg::Flag),
    Spec::new("group", Some('g'), Arg::Required),
    Spec::new("supp-group", Some('G'), Arg::Required),
    Spec::new("pty", Some('P'), Arg::Flag),
    Spec::new("no-pty", Some('T'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    // Last, so su's table can leave it out.
    Spec::new("user", Some('u'), Arg::Required),
];

/// An account nobody here can name.
const UNKNOWN: &str = "does not exist or the user entry does not contain all the required fields";
/// What may end su while it waits for a password.
const ENDING: [i32; 4] = [SIGHUP, SIGINT, SIGQUIT, SIGTERM];

pub fn su(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    main("su", version, argv)
}
pub fn runuser(version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    main("runuser", version, argv)
}
fn main(name: &'static str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let (help, specs) = match name {
        "su" => (SU_HELP, &SPECS[..SPECS.len() - 1]),
        _ => (RUNUSER_HELP, SPECS),
    };
    let parsed = match parse(name, version, help, specs, &args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let caller = Caller::new(name);
    caller.run(&parsed).unwrap_or_else(|status| status).into()
}

struct Caller {
    name: &'static str,
    uid: u32,
    umask: u32,
    limits: Vec<(Limit, [Option<u64>; 2])>,
}

/// The arguments, resolved.
struct Request<'a> {
    target: &'a OsStr,
    login: bool,
    preserve: bool,
    command: Option<&'a OsStr>,
    operands: &'a [&'a OsStr],
    /// runuser -u: run the operands without a shell.
    direct: bool,
}

impl Caller {
    /// A low limit must not stop an account file from being read or a refusal
    /// from being logged. The program run later gets the caller's limits back.
    fn new(name: &'static str) -> Self {
        let mut limits = Vec::new();
        if bu_sys::user_ids().1 == 0 {
            for which in [
                Limit::Cpu,
                Limit::FileSize,
                Limit::Data,
                Limit::AddressSpace,
                Limit::Files,
            ] {
                let Ok(values) = shell::limit(which) else {
                    continue;
                };
                let wanted = match which {
                    Limit::Files => [values[0], values[1]].map(|v| v.map(|n| n.max(64))),
                    _ => [None, None],
                };
                if wanted != values && shell::set_limit(which, wanted).is_ok() {
                    limits.push((which, values));
                }
            }
        }
        Self {
            name,
            uid: session::real_uid(),
            umask: bu_sys::replace_umask(0o077),
            limits,
        }
    }
    fn fail(&self, parts: &[&[u8]]) -> u8 {
        complain(self.name, parts);
        1
    }

    fn run(&self, parsed: &Parsed) -> Result<u8, u8> {
        let request = self.request(parsed)?;
        let (_, effective) = bu_sys::user_ids();
        if self.name == "runuser" && (self.uid, effective) != (0, 0) {
            return Err(self.fail(&[b"may not be used by non-root users"]));
        }
        if effective != 0 {
            return Err(self.fail(&[b"must be installed set-user-ID root"]));
        }
        let defs = LoginDefs::read(root());
        let mut status = self.authorize(&request, &defs)?;
        let account = &mut status.entry.account;
        self.groups(parsed, account)?;
        let config = Config::load(match self.name {
            "su" => &["etc/login.defs", "etc/default/su"],
            _ => &["etc/login.defs", "etc/default/runuser"],
        });
        // The account's own shell, unless the caller may choose another.
        let wanted = value(parsed, "shell").map(OsStr::to_owned);
        let inherited = || std::env::var_os("SHELL").filter(|_| request.preserve);
        let shell = wanted
            .or_else(inherited)
            .filter(|_| self.uid == 0 || status.shell_listed)
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| OsString::from(&account.shell));
        let env = self.environment(&request, account, &shell, &config, parsed);

        let mut args: Vec<OsString> = Vec::new();
        if has(parsed, "fast") && !request.direct {
            args.push("-f".into());
        }
        if let Some(command) = request.command {
            args.extend(["-c".into(), command.to_owned()]);
        }
        let mut operands = request.operands.iter().map(|&word| word.to_owned());
        let (file, arg0) = if request.direct {
            let command = operands.next().unwrap_or_default();
            (command.clone(), command)
        } else {
            let arg0 = launch::arg0(&shell, request.login);
            // A bare name is a file here, not a search through PATH.
            let bare = !shell.as_bytes().contains(&b'/');
            let mut file = OsString::from(if bare { "./" } else { "" });
            file.push(shell);
            (file, arg0)
        };
        args.extend(operands);
        let last = |name| parsed.options.iter().rposition(|o| o.name == name);
        let mode = if last("pty") > last("no-pty") {
            Session::Pty
        } else if has(parsed, "command") && !has(parsed, "session-command") {
            // Without a controlling terminal the command cannot push input
            // into the caller's session.
            Session::New
        } else {
            Session::Same
        };
        Ok(Start {
            name: self.name,
            account,
            umask: if request.login {
                defs.umask
            } else {
                self.umask
            },
            limits: &self.limits,
            enter_home: request.login,
            env,
            file,
            arg0,
            args,
            greet: None,
        }
        .run(mode))
    }

    fn request<'a>(&self, parsed: &'a Parsed<'a>) -> Result<Request<'a>, u8> {
        let mut operands = &parsed.operands[..];
        let mut login = has(parsed, "login");
        if operands.first().is_some_and(|word| *word == "-") {
            login = true;
            operands = &operands[1..];
        }
        let command = parsed
            .options
            .iter()
            .rev()
            .find(|o| matches!(o.name, "command" | "session-command"))
            .and_then(|o| o.value);
        let mut preserve = has(parsed, "preserve-environment");
        if login && preserve {
            complain(
                self.name,
                &[b"ignoring --preserve-environment, it's mutually exclusive with --login"],
            );
            preserve = false;
        }
        let user = value(parsed, "user");
        let target = if let Some(user) = user {
            if login || command.is_some() || has(parsed, "shell") || has(parsed, "fast") {
                return Err(self.fail(&[
                    b"options --{shell,fast,command,session-command,login} and --user are mutually exclusive",
                ]));
            }
            if operands.is_empty() {
                return Err(self.fail(&[b"no command was specified"]));
            }
            user
        } else {
            let target = operands.first().copied();
            operands = operands.get(1..).unwrap_or_default();
            target.unwrap_or(OsStr::new("root"))
        };
        Ok(Request {
            target,
            login,
            preserve,
            command,
            operands,
            direct: user.is_some(),
        })
    }

    /// Decide whether this caller may become the account, and log the answer.
    fn authorize(&self, request: &Request<'_>, defs: &LoginDefs) -> Result<Status, u8> {
        let caller = session::caller_name(root());
        let tty = session::terminal_name(0).unwrap_or_else(|| "-".into());
        let shown = request.target.to_string_lossy();
        // A name that is not text cannot be an account's.
        let found = request
            .target
            .to_str()
            .ok_or_else(|| "unknown or malformed account".to_string())
            .and_then(|name| session::inspect(root(), name));
        let refuse = |why: &str, delay: bool| {
            let why = why.replace(' ', "-");
            let _ = log(self.name, &caller, &shown, &tty, Some(&why), "");
            let origin = Origin::local(tty.as_bytes());
            let pid = std::process::id();
            let _ = Store(root()).refused(&origin, pid, request.target.as_bytes());
            // The delay comes after the records, so ending su during the delay
            // does not hide the attempt.
            let _ = bu_sys::SignalSet::default().restore();
            if delay {
                defs.fail_wait();
            }
        };
        if self.uid == 0 {
            let status = match found {
                Ok(status) => status,
                Err(why) => {
                    refuse(&why, false);
                    return Err(self.fail(&[
                        b"user ",
                        request.target.as_bytes(),
                        b" ",
                        UNKNOWN.as_bytes(),
                    ]));
                }
            };
            if status.expired && self.name == "su" {
                refuse("account expired", true);
                return Err(self.fail(&[b"Authentication failure"]));
            }
            return self.accept(&caller, &tty, request, status);
        }
        let wheel = session::account_by_uid(root(), self.uid)
            .is_some_and(|a| a.groups.contains(&session::WHEEL_GROUP));
        if !wheel && found.as_ref().is_ok_and(|s| s.entry.account.uid == 0) {
            refuse("not-wheel", false);
            return Err(self.fail(&[b"only members of group wheel may become root"]));
        }
        let terminal = File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| {
                let reason = bu_diag::file_error(&e);
                self.fail(&[b"no terminal for the password: ", reason.as_bytes()])
            })?;
        let input = Input::new(terminal.as_fd(), None, &ENDING);
        let error = |e: std::io::Error| self.fail(&[e.to_string().as_bytes()]);
        let stopped = |stop: Stop| match stop {
            Stop::Signal(sig) => input::die(sig),
            Stop::Failed(why) => self.fail(&[why.as_bytes()]),
            Stop::End | Stop::Timeout => self.fail(&[b"no password was given"]),
        };
        let _stop = Held::set(&[SIGTSTP], Sigaction::ignore()).map_err(error)?;
        let _ending = input.catch().map_err(error)?;
        let secret = input.secret(b"Password: ").map_err(stopped)?;
        // From here to the log record the caller cannot end su and hide
        // a guess.
        let unblock = input::all_signals().block().map_err(error)?;
        let status = match check(found, &secret) {
            Ok(status) => status,
            Err(why) => {
                drop(secret);
                refuse(&why, true);
                return Err(self.fail(&[b"Authentication failure"]));
            }
        };
        if status.age == PasswordAge::ChangeRequired {
            unblock.restore().map_err(error)?;
            input.print(b"The password has expired. Choose a new one.\n");
            renew(&input, &status.entry.account, &secret).map_err(stopped)?;
            input::all_signals().block().map_err(error)?;
        }
        drop(secret);
        let accepted = self.accept(&caller, &tty, request, status);
        unblock.restore().map_err(error)?;
        accepted
    }

    fn accept(
        &self,
        caller: &str,
        tty: &str,
        request: &Request<'_>,
        status: Status,
    ) -> Result<Status, u8> {
        let account = &status.entry.account;
        let command = match (request.command, request.operands.first()) {
            (Some(command), _) => command.to_string_lossy(),
            (None, Some(command)) if request.direct => command.to_string_lossy(),
            _ => account.shell.as_str().into(),
        };
        // Without a record there is no session.
        log(self.name, caller, &account.name, tty, None, &command)
            .map_err(|why| self.fail(&[b"auth log: ", why.as_bytes()]))?;
        Ok(status)
    }

    fn groups(&self, parsed: &Parsed, account: &mut Account) -> Result<(), u8> {
        let find = |name: &OsStr| {
            launch::group(name)
                .map_err(|e| self.fail(&[b"/etc/group: ", bu_diag::file_error(&e).as_bytes()]))?
                .ok_or_else(|| self.fail(&[b"group ", name.as_bytes(), b" does not exist"]))
        };
        let primary = value(parsed, "group").map(find).transpose()?;
        let mut extra = Vec::new();
        for option in parsed.options.iter().filter(|o| o.name == "supp-group") {
            extra.push(find(option.value.unwrap_or_default())?);
        }
        if primary.is_none() && extra.is_empty() {
            return Ok(());
        }
        if self.uid != 0 {
            return Err(self.fail(&[b"only root can specify alternative groups"]));
        }
        let old = account.gid;
        account.gid = primary.or(extra.first().copied()).unwrap_or(old);
        if extra.is_empty() {
            account.groups.retain(|&gid| gid != old);
        } else {
            account.groups = extra;
        }
        if !account.groups.contains(&account.gid) {
            account.groups.push(account.gid);
        }
        Ok(())
    }

    fn environment(
        &self,
        request: &Request<'_>,
        account: &Account,
        shell: &OsStr,
        config: &Config,
        parsed: &Parsed,
    ) -> Env {
        if request.login {
            let listed = value(parsed, "whitelist-environment").unwrap_or_default();
            let mut env = launch::login_env(account, config, None, |key| {
                key == "COLORTERM"
                    || key == "NO_COLOR"
                    || listed
                        .as_bytes()
                        .split(|&b| b == b',')
                        .any(|name| name == key.as_bytes())
            });
            env.insert("SHELL".into(), shell.to_owned());
            return env;
        }
        let mut env: Env = std::env::vars_os().collect();
        if request.preserve {
            return env;
        }
        env.insert("HOME".into(), OsString::from(&account.home));
        // runuser -u starts no shell, so SHELL stays the caller's.
        if !request.direct {
            env.insert("SHELL".into(), shell.to_owned());
        }
        // runuser(1) leaves these two alone when the target is root. su(1) does
        // too, but Breenix's su names root (docs/users/login.md).
        if account.uid != 0 || self.name == "su" {
            for key in ["USER", "LOGNAME"] {
                env.insert(key.into(), OsString::from(&account.name));
            }
        }
        // A root shell does not search directories its caller chose.
        let configured = config
            .path(launch::path_items(account))
            .filter(|_| config.yes("ALWAYS_SET_PATH", false));
        let fixed =
            (account.uid == 0 && !request.direct).then_some(session::SECURE_PATH.as_bytes());
        if let Some(path) = configured.or(fixed) {
            env.insert("PATH".into(), OsStr::from_bytes(path).to_owned());
        }
        env
    }
}

/// The account rules for a caller who typed a password. A failure takes the
/// time of one password check and gets the same answer.
pub(crate) fn check(found: Result<Status, String>, secret: &Secret) -> Result<Status, String> {
    let status = match found {
        Ok(status) if !status.entry.password_locked() => status,
        other => {
            decoy(&secret.0);
            other?;
            return Err("password".into());
        }
    };
    let matches = status.entry.secret_matches(&secret.0);
    if status.expired {
        return Err("account expired".into());
    }
    if !status.shell_listed {
        return Err("login shell not listed in /etc/shells".into());
    }
    if !matches {
        return Err("password".into());
    }
    if status.age == PasswordAge::Inactive {
        return Err("password expired".into());
    }
    Ok(status)
}
