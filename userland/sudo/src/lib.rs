//! sudo(8): run a command as another user, as sudoers(5) allows it. Written
//! from the two manuals. Installed set-user-ID root, so everything before the
//! identity change treats the arguments, the environment, the limits, and the
//! signals as hostile.
//!
//! The order of the checks is fixed: the policy files, the caller's account,
//! the rule for this command, then the caller's password. A caller whose
//! command no rule allows types the password first and learns the answer
//! after it. The answers go to the auth log, and a command whose record cannot
//! be written does not run.
#![forbid(unsafe_code)]
mod env;
mod list;
mod request;
mod stamp;

use bu_accounts::{self as accounts, parse::PasswordAge, policy, Account, Database};
use bu_login::{
    input::{self, Held, Input, Stop},
    launch::{self, Limits, Session, Start},
    session::{self, LoginDefs},
    su,
};
use bu_sudoers::{Grant, Person, Policy, Wish};
use bu_sys::{
    handlers::caught,
    shell::{self, Fork},
    signal::{Sigaction, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP},
};
use request::{Mode, Refusal, Request, Shell};
use stamp::Stamp;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

const NAME: &str = "sudo";
const PROMPT: &[u8] = b"[sudo] password for %p: ";
/// How long one prompt waits.
const PATIENCE: Duration = Duration::from_secs(300);
/// What may end sudo while it waits for a password.
const ENDING: [i32; 4] = [SIGHUP, SIGINT, SIGQUIT, SIGTERM];

fn root() -> &'static Path {
    Path::new("/")
}

/// One line on standard error, with the operands' own bytes.
fn say(parts: &[&[u8]]) {
    let line = [b"sudo: ", &parts.concat()[..], b"\n"].concat();
    let _ = io::stderr().lock().write_all(&line);
}
/// The exit status of everything sudo itself refuses.
fn fail(parts: &[&[u8]]) -> u8 {
    say(parts);
    1
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let diag = bu_diag::Diagnostics(NAME);
    let request = match request::parse(&args) {
        Ok(request) => request,
        Err(Refusal::Policy(why)) => return fail(&[why.as_bytes()]).into(),
        Err(Refusal::Usage(why)) => {
            say(&[why.as_bytes()]);
            eprint!("{}", request::USAGE);
            return ExitCode::FAILURE;
        }
    };
    match request.mode {
        Mode::Help => return diag.report_help(request::HELP, 0),
        Mode::Version => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
        _ => {}
    }
    if bu_sys::user_ids().1 != 0 {
        return fail(&[b"sudo must be owned by uid 0 and have the setuid bit set"]).into();
    }
    let umask = bu_sys::replace_umask(0o077);
    let limits = launch::raise_limits();
    run(&request, umask, &limits)
        .unwrap_or_else(|status| status)
        .into()
}

/// An account and what the rules need to know about it.
struct Known {
    account: Account,
    person: Person,
}
impl Known {
    fn new(db: &Database, account: Account) -> Self {
        let mut gids = account.groups.clone();
        gids.push(account.gid);
        let groups = policy::group_names(&db.group, &account.name, account.gid);
        let person = Person {
            name: account.name.clone().into_bytes(),
            uid: account.uid,
            gids,
            groups: groups.into_iter().map(String::into_bytes).collect(),
        };
        Self { account, person }
    }
    /// A name, or `#` and a number.
    fn find(db: &Database, word: &OsStr) -> Result<Self, u8> {
        let text = word.to_str().unwrap_or("");
        let account = match text.strip_prefix('#') {
            Some(id) => accounts::parse::id(id.as_bytes())
                .and_then(|uid| session::account_by_uid(root(), uid)),
            None => db.account(text),
        };
        let account = account.ok_or_else(|| fail(&[b"unknown user ", word.as_bytes()]))?;
        Ok(Self::new(db, account))
    }
}

/// A group's name and ID.
type Group = (Vec<u8>, u32);

/// A group by name, or by `#` and a number.
fn group(word: &OsStr) -> Result<Group, u8> {
    let rows = fs::read(root().join("etc/group"))
        .map_err(|e| fail(&[b"/etc/group: ", bu_diag::file_error(&e).as_bytes()]))?;
    let id = word.as_bytes().strip_prefix(b"#").map(accounts::parse::id);
    rows.split(|&b| b == b'\n')
        .filter_map(accounts::parse::Group::parse)
        .find(|row| match id {
            Some(id) => id == Some(row.gid),
            None => row.fields[0] == word.as_bytes(),
        })
        .map(|row| (row.fields[0].to_vec(), row.gid))
        .ok_or_else(|| fail(&[b"unknown group ", word.as_bytes()]))
}

/// A command's file as found, and the same file with the symbolic links in
/// its directory resolved.
struct Found {
    /// The path as named or as found in the search path, which -l prints.
    shown: PathBuf,
    /// The resolved path: the rules judge it, and it is what runs.
    real: PathBuf,
}

/// The file a command names.
fn resolve(word: &OsStr, search: &OsStr) -> Option<Found> {
    let program = |path: PathBuf| {
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
        let dir = fs::canonicalize(path.parent()?).ok()?;
        let real = dir.join(path.file_name()?);
        Some(Found { shown: path, real })
    };
    let here = std::env::current_dir().ok();
    if word.as_bytes().contains(&b'/') {
        return match here {
            Some(here) => program(here.join(word)).map(|found| Found {
                // An absolute name is shown as written; a relative one, resolved.
                shown: if Path::new(word).is_absolute() { word.into() } else { found.real.clone() },
                real: found.real,
            }),
            None => program(word.into()).filter(|_| Path::new(word).is_absolute()),
        };
    }
    let (mut dirs, mut last) = (Vec::new(), Vec::new());
    for dir in search.as_bytes().split(|&b| b == b':') {
        // sudo(8): the current directory comes last, wherever it is in PATH.
        if dir.is_empty() || dir == b"." {
            last.extend(here.clone());
        } else {
            dirs.extend(here.as_ref().map(|here| here.join(OsStr::from_bytes(dir))));
            if here.is_none() && dir.starts_with(b"/") {
                dirs.push(OsStr::from_bytes(dir).into());
            }
        }
    }
    dirs.into_iter()
        .chain(last)
        .find_map(|dir| program(dir.join(word)))
}

/// One invocation, once its caller is known.
struct Call<'a> {
    request: &'a Request,
    policy: Policy,
    caller: Known,
    host: Vec<u8>,
    tty: Option<String>,
    defs: LoginDefs,
    stamp: Option<Stamp>,
    /// For the records: the target and the command.
    target: String,
    command: Vec<u8>,
}

fn run(request: &Request, umask: u32, limits: &Limits) -> Result<u8, u8> {
    let uid = session::real_uid();
    let failed = |e: io::Error| fail(&[b"remembered authentications: ", e.to_string().as_bytes()]);
    match request.mode {
        Mode::Remove => return stamp::forget_all(uid).map(|()| 0).map_err(failed),
        Mode::Reset => {
            let forgotten = Stamp::new(uid).map_or(Ok(()), |stamp| stamp.forget());
            return forgotten.map(|()| 0).map_err(failed);
        }
        _ => {}
    }
    let db = Database::read_for_login(root()).map_err(|why| fail(&[why.as_bytes()]))?;
    let caller = session::account_by_uid(root(), uid)
        .map(|account| Known::new(&db, account))
        .ok_or_else(|| fail(&[b"you do not exist in the passwd database"]))?;
    let host = bu_sys::system_fields().map_or_else(
        |_| b"localhost".to_vec(),
        |fields| fields[1].as_bytes().to_vec(),
    );
    let words: Vec<_> = request.command.iter().map(|word| word.as_bytes()).collect();
    let mut call = Call {
        request,
        policy: Policy::default(),
        command: words.join(&b' '),
        target: request
            .user
            .as_deref()
            .map_or("root".into(), |user| user.to_string_lossy().into_owned()),
        tty: session::stdin_terminal(),
        defs: LoginDefs::read(root()),
        stamp: Stamp::new(uid),
        caller,
        host,
    };
    call.policy = bu_sudoers::installed(root(), &call.host).map_err(|(_, errors)| {
        for error in errors {
            say(&[&error.bytes()]);
        }
        call.refuse("policy", &[b"no valid sudoers sources found, quitting"])
    })?;
    if uid != 0 {
        // An expired account, or one without a login shell, has no rights
        // left to lend, with or without a password.
        session::validate(root(), &call.caller.account.name)
            .map_err(|_| call.refuse("caller", &[b"your account may not use sudo"]))?;
    }
    match request.mode {
        Mode::Validate => call.validate(),
        Mode::List => call.list(&db),
        _ => call.start(&db, umask, limits),
    }
}

impl Call<'_> {
    fn log(&self, refused: Option<&str>) -> accounts::Result<()> {
        accounts::log(
            root(),
            &accounts::session::Record {
                program: NAME,
                user: &self.caller.account.name,
                target: &self.target,
                tty: self.tty.as_deref().unwrap_or("-"),
                refused,
                // The log keeps printable ASCII only.
                cmd: &String::from_utf8_lossy(&self.command),
            },
        )
    }
    fn refuse(&self, why: &str, parts: &[&[u8]]) -> u8 {
        let _ = self.log(Some(why));
        fail(parts)
    }

    fn list(&mut self, db: &Database) -> Result<u8, u8> {
        let request = self.request;
        let (target, group) = self.target(db)?;
        let other = request.other.as_deref();
        let subject = match other {
            Some(other) => Known::find(db, other)?,
            None => Known::new(db, self.caller.account.clone()),
        };
        // sudoers(5), listpw: one rule that needs no password is enough.
        let free = self.commands().any(|passwd| passwd == Some(false));
        self.command.splice(0..0, *b"list ");
        self.authenticate(!free)?;
        if subject.account.uid != self.caller.account.uid && self.caller.account.uid != 0 {
            let zero = Known::find(db, OsStr::new("root"))?;
            let all = [&zero, &subject].iter().any(|target| {
                let wish = self.wish(&self.caller, target, None);
                self.policy.allows_everything(&wish)
            });
            if !all {
                let whose = subject.person.name;
                return Err(self.refuse(
                    "policy",
                    &[
                        b"Sorry, user ",
                        &self.caller.person.name,
                        b" is not allowed to list the rules of ",
                        &whose,
                        b" on ",
                        &self.host,
                        b".",
                    ],
                ));
            }
        }
        let mut out = Vec::new();
        if request.command.is_empty() {
            if self.policy.entries(&subject.person).next().is_none() {
                out = [
                    b"User ",
                    &subject.person.name[..],
                    b" is not allowed to run sudo on ",
                    &self.host,
                    b".\n",
                ]
                .concat();
                // The answer about oneself is also the exit status.
                print(&out)?;
                return Ok(u8::from(other.is_none()));
            }
            let host = request
                .host
                .as_deref()
                .map_or(&self.host[..], |h| h.as_bytes());
            out.extend(list::rules(
                &self.policy,
                &subject.person,
                host,
                request.long,
            ));
        } else {
            let (found, args) = self.program()?;
            let wish = self.wish(&subject, &target, group.as_ref());
            let Some(grant) = self.policy.decide(&wish, &found.real, &args) else {
                return Ok(1);
            };
            if request.long {
                out.extend(list::rule(&grant));
            }
            out.extend(found.shown.as_os_str().as_bytes());
            for arg in &args {
                out.push(b' ');
                out.extend(arg.as_bytes());
            }
            out.push(b'\n');
        }
        print(&out)?;
        Ok(0)
    }

    fn validate(&mut self) -> Result<u8, u8> {
        self.command = b"validate".to_vec();
        // sudoers(5), verifypw: each rule has to be one without a password.
        let mut all = self.commands().peekable();
        let free = all.peek().is_some() && all.all(|passwd| passwd == Some(false));
        let known = self.policy.entries(&self.caller.person).next().is_some();
        self.authenticate(!free)?;
        if !known && self.caller.account.uid != 0 {
            return Err(self.unknown());
        }
        let keep = !self.request.no_update && !self.request.fresh;
        if let Some(stamp) = self.stamp.as_ref().filter(|_| keep) {
            stamp.update().map_err(|e| {
                fail(&[b"authentication not remembered: ", e.to_string().as_bytes()])
            })?;
        }
        Ok(0)
    }

    /// The password tag of each command that the caller's rules allow.
    fn commands(&self) -> impl Iterator<Item = Option<bool>> + '_ {
        self.policy
            .entries(&self.caller.person)
            .flat_map(|spec| &spec.commands)
            .filter(|command| !command.negated)
            .map(|command| command.passwd)
    }
    fn unknown(&self) -> u8 {
        self.refuse(
            "policy",
            &[&self.caller.person.name, b" is not in the sudoers file."],
        )
    }

    fn target(&self, db: &Database) -> Result<(Known, Option<Group>), u8> {
        let group = self.request.group.as_deref().map(group).transpose()?;
        let target = match (&self.request.user, &group) {
            (Some(user), _) => Known::find(db, user)?,
            (None, Some(_)) => Known::new(db, self.caller.account.clone()),
            (None, None) => Known::find(db, OsStr::new("root"))?,
        };
        Ok((target, group))
    }
    fn wish<'a>(&self, caller: &'a Known, target: &'a Known, group: Option<&'a Group>) -> Wish<'a> {
        Wish {
            caller: &caller.person,
            target: &target.person,
            named: self.request.user.is_some() || group.is_none(),
            group: group.map(|(name, gid)| (&name[..], *gid)),
        }
    }
    fn program(&self) -> Result<(Found, Vec<OsString>), u8> {
        let word = &self.request.command[0];
        let found = resolve(word, &env::search_path(&self.policy.defaults))
            .ok_or_else(|| self.refuse("not-found", &[word.as_bytes(), b": command not found"]))?;
        Ok((found, self.request.command[1..].to_vec()))
    }

    fn start(&mut self, db: &Database, umask: u32, limits: &Limits) -> Result<u8, u8> {
        let request = self.request;
        let (mut target, group) = self.target(db)?;
        self.target = target.account.name.clone();

        let mut shell = OsString::new();
        let (path, args, arg0) = match request.shell {
            None => {
                let (found, args) = self.program()?;
                let arg0 = found.real.clone().into_os_string();
                (found.real, args, arg0)
            }
            Some(kind) => {
                shell = match kind {
                    Shell::Login => OsString::from(&target.account.shell),
                    Shell::Caller => std::env::var_os("SHELL")
                        .filter(|shell| !shell.is_empty())
                        .unwrap_or_else(|| OsString::from(&self.caller.account.shell)),
                };
                let path = resolve(&shell, &env::search_path(&self.policy.defaults))
                    .ok_or_else(|| {
                        self.refuse("not-found", &[shell.as_bytes(), b": command not found"])
                    })?
                    .real;
                let mut args = Vec::new();
                if !request.command.is_empty() {
                    args = vec!["-c".into(), request::escaped(&request.command)];
                }
                (path, args, launch::arg0(&shell, kind == Shell::Login))
            }
        };
        self.command = path.as_os_str().as_bytes().to_vec();
        for arg in &args {
            self.command.push(b' ');
            self.command.extend(arg.as_bytes());
        }

        let wish = self.wish(&self.caller, &target, group.as_ref());
        let grant = self.policy.decide(&wish, &path, &args);
        // Callers who keep their own identity need no password.
        let same = target.account.uid == self.caller.account.uid
            && group
                .as_ref()
                .is_none_or(|(_, gid)| self.caller.person.gids.contains(gid));
        let needs = !same || grant.is_none();
        self.authenticate(needs && grant.as_ref().is_none_or(Grant::needs_password))?;
        let Some(grant) = grant else {
            if self.policy.entries(&self.caller.person).next().is_none() {
                return Err(self.unknown());
            }
            let mut whom = target.person.name.clone();
            if let Some((name, _)) = &group {
                whom.push(b':');
                whom.extend(name);
            }
            return Err(self.refuse(
                "policy",
                &[
                    b"Sorry, user ",
                    &self.caller.person.name,
                    b" is not allowed to execute '",
                    &self.command,
                    b"' as ",
                    &whom,
                    b" on ",
                    &self.host,
                    b".",
                ],
            ));
        };

        let scene = env::Scene {
            request,
            defaults: &self.policy.defaults,
            free: grant.setenv(&self.policy.defaults),
            caller: &self.caller.account,
            target: &target.account,
            shell: &shell,
            path: path.as_os_str(),
            args: &args,
            tty: self.tty.as_deref(),
        };
        let env = env::build(&scene, std::env::vars_os())
            .map_err(|why| self.refuse("environment", &[&why]))?;

        let account = &mut target.account;
        if request.preserve_groups {
            account.groups = session::groups();
        }
        if let Some((_, gid)) = group {
            account.gid = gid;
            if !account.groups.contains(&gid) {
                account.groups.push(gid);
            }
        }
        // Without a record the command does not run.
        self.log(None)
            .map_err(|why| fail(&[b"auth log: ", why.as_bytes()]))?;
        if request.background {
            match shell::fork().map_err(|e| fail(&[b"fork: ", e.to_string().as_bytes()]))? {
                Fork::Parent(_) => return Ok(0),
                Fork::Child => {}
            }
        }
        // The command gets the standard streams only.
        bu_sys::accounts::session::close_from(3)
            .map_err(|e| fail(&[b"close files: ", e.to_string().as_bytes()]))?;
        let start = Start {
            name: NAME,
            account: &target.account,
            // sudoers(5): at least as strict as the caller's own mask.
            umask: umask | 0o022,
            limits,
            enter_home: request.shell == Some(Shell::Login),
            env,
            file: path.into_os_string(),
            arg0,
            args,
            greet: None,
        };
        // sudoers(5) use_pty: from a terminal, the command gets a
        // pseudoterminal of its own, so it cannot push input into the
        // caller's. A background command keeps the plain path.
        if self.policy.defaults.use_pty
            && !request.background
            && bu_sys::isatty(io::stdin().as_fd())
        {
            return Ok(start.run(Session::Pty));
        }
        // This returns only when the command could not start.
        start.run(Session::Same);
        Ok(1)
    }

    /// Make sure the caller is the account's owner, unless `needed` is false.
    fn authenticate(&self, needed: bool) -> Result<(), u8> {
        let account = &self.caller.account;
        if !needed || account.uid == 0 {
            return Ok(());
        }
        let timeout = self.policy.defaults.timestamp_timeout;
        let stamp = self.stamp.as_ref().filter(|_| !self.request.fresh);
        if stamp.is_some_and(|stamp| stamp.valid(timeout)) {
            return Ok(());
        }
        if self.request.non_interactive {
            return Err(self.refuse("password-required", &[b"a password is required"]));
        }
        self.ask()?;
        if let Some(stamp) = stamp.filter(|_| !self.request.no_update && timeout != 0.0) {
            if let Err(e) = stamp.update() {
                say(&[b"authentication not remembered: ", e.to_string().as_bytes()]);
            }
        }
        Ok(())
    }

    fn prompt(&self) -> Vec<u8> {
        let given = self.request.prompt.clone();
        let text = given.or_else(|| std::env::var_os("SUDO_PROMPT"));
        let text = text.as_deref().map_or(PROMPT, OsStr::as_bytes);
        let mut prompt = if self.request.bell {
            b"\x07".to_vec()
        } else {
            Vec::new()
        };
        let mut rest = text.iter().copied();
        while let Some(byte) = rest.next() {
            let mut next = rest.clone();
            let name = &self.caller.person.name;
            let short = self.host.split(|&b| b == b'.').next().unwrap_or_default();
            let value = match next.next().filter(|_| byte == b'%') {
                Some(b'H') => &self.host[..],
                Some(b'h') => short,
                Some(b'p' | b'u') => name,
                Some(b'U') => self.target.as_bytes(),
                Some(b'%') => b"%",
                _ => {
                    prompt.push(byte);
                    continue;
                }
            };
            prompt.extend(value);
            rest = next;
        }
        prompt
    }

    /// Ask for the caller's password until it is right or the tries are used.
    fn ask(&self) -> Result<(), u8> {
        let terminal;
        let stdin = io::stdin();
        let fd: BorrowedFd = if self.request.stdin {
            stdin.as_fd()
        } else {
            terminal = File::options()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .map_err(|_| {
                    self.refuse("terminal", &[
                        b"a terminal is required to read the password; use the -S option to read it from standard input",
                    ])
                })?;
            terminal.as_fd()
        };
        let error = |e: io::Error| fail(&[e.to_string().as_bytes()]);
        let _stop = Held::set(&[SIGTSTP], Sigaction::ignore()).map_err(error)?;
        let _ending = Held::set(&ENDING, Sigaction::counted()).map_err(error)?;
        // The caller may send signals to a process with the caller's real ID,
        // and a SIGKILL would hide a wrong guess from the log.
        bu_sys::process::setuid(0).map_err(error)?;
        let prompt = self.prompt();
        let mut wrong = 0;
        while wrong < self.policy.defaults.passwd_tries {
            let input = Input::new(fd, Some(Instant::now() + PATIENCE), &ENDING);
            let typed = if self.request.stdin {
                let _ = io::stderr().lock().write_all(&prompt);
                input.secret_line()
            } else {
                input.secret(&prompt)
            };
            let secret = match typed {
                Ok(secret) => secret,
                Err(Stop::Signal(sig)) => input::die(sig),
                Err(stop) => {
                    let why = match &stop {
                        Stop::Timeout => "timed out reading password",
                        Stop::Failed(why) => why,
                        _ => "no password was provided",
                    };
                    return Err(self.refuse("password-input", &[why.as_bytes()]));
                }
            };
            // From here to the record a signal from the terminal has to wait.
            let unblock = input::all_signals().block().map_err(error)?;
            let found = session::inspect(root(), &self.caller.account.name);
            let checked = su::check(found, &secret).and_then(|status| {
                if status.age == PasswordAge::Current && status.entry.password_matches(&secret.0) {
                    return Ok(());
                }
                // The right password, but it has to be changed first.
                Err("password expired".into())
            });
            drop(secret);
            let Err(why) = checked else {
                unblock.restore().map_err(error)?;
                return match ENDING.into_iter().find(|&sig| caught(sig) != 0) {
                    Some(sig) => input::die(sig),
                    None => Ok(()),
                };
            };
            let logged = self.log(Some(&why.replace(' ', "-")));
            unblock.restore().map_err(error)?;
            logged.map_err(|why| fail(&[b"auth log: ", why.as_bytes()]))?;
            if why == "password expired" {
                return Err(fail(&[b"your password has expired; change it with passwd"]));
            }
            self.defs.fail_wait();
            wrong += 1;
            if wrong < self.policy.defaults.passwd_tries {
                let _ = io::stderr().lock().write_all(b"Sorry, try again.\n");
            }
        }
        let plural = if wrong == 1 { "" } else { "s" };
        Err(fail(&[format!(
            "{wrong} incorrect password attempt{plural}"
        )
        .as_bytes()]))
    }
}

fn print(text: &[u8]) -> Result<(), u8> {
    bu_io::stdout(|out| out.write_all(text))
        .map_err(|e| fail(&[b"write error: ", bu_diag::file_error(&e).as_bytes()]))
}

#[test]
fn a_named_path_is_shown_as_written_and_judged_resolved() {
    let base = std::env::temp_dir().join(format!("sudo-resolve-{}", std::process::id()));
    let real = base.join("usr/bin");
    fs::create_dir_all(&real).unwrap();
    let tool = real.join("tool");
    fs::write(&tool, b"").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("usr/bin", base.join("bin")).unwrap();
    let named = base.join("bin/tool");
    let found = resolve(named.as_os_str(), OsStr::new("")).unwrap();
    let searched = resolve(OsStr::new("tool"), base.join("bin").as_os_str()).unwrap();
    let canonical = fs::canonicalize(&tool).unwrap();
    fs::remove_dir_all(&base).unwrap();
    assert_eq!((found.shown, &found.real), (named, &canonical));
    assert_eq!((searched.shown, searched.real), (base.join("bin/tool"), canonical));
}
