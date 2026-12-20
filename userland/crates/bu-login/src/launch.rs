//! Become the account, then replace this process with its program. Between
//! the identity change and exec come the umask, the home directory, and the
//! greeting, which must happen with the account's own rights.
use super::{complain, config::Config, proxy};
use bu_sys::{
    launch,
    shell::{self, Fork, Limit},
    signal::{self, *},
    Signal, SignalSet,
};
use libbreenix::accounts::{self, session, Account};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::{CommandExt, ExitStatusExt},
    },
    process::{Command, ExitStatus},
    time::{Duration, Instant},
};

pub type Env = BTreeMap<OsString, OsString>;
/// Resource limits and their soft and hard values.
pub type Limits = Vec<(Limit, [Option<u64>; 2])>;

/// For a set-user-ID program. A low limit must not stop an account file from
/// being read or a refusal from being logged. The result has the caller's
/// limits, for the program that runs later.
pub fn raise_limits() -> Limits {
    let mut limits = Vec::new();
    if bu_sys::user_ids().1 != 0 {
        return limits;
    }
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
            Limit::Files => values.map(|v| v.map(|n| n.max(64))),
            _ => [None, None],
        };
        if wanted != values && shell::set_limit(which, wanted).is_ok() {
            limits.push((which, values));
        }
    }
    limits
}

/// How the program relates to the caller's session.
pub enum Session {
    /// Replace this process.
    Same,
    /// Run in a session of its own without a controlling terminal.
    New,
    /// Run in a session of its own on a new pseudoterminal.
    Pty,
}

pub struct Start<'a> {
    pub name: &'a str,
    /// With the groups and the primary group the program is to have.
    pub account: &'a Account,
    pub umask: u32,
    /// The caller's resource limits, if this program raised its own.
    pub limits: &'a [(Limit, [Option<u64>; 2])],
    pub enter_home: bool,
    pub env: Env,
    pub file: OsString,
    pub arg0: OsString,
    pub args: Vec<OsString>,
    /// What to print once the identity and the directory are the account's.
    pub greet: Option<&'a dyn Fn()>,
}

/// A login environment: the account's values over the variables `keep`
/// selects from the caller's environment.
pub fn login_env(
    account: &Account,
    config: &Config,
    default_term: Option<&str>,
    keep: impl Fn(&OsStr) -> bool,
) -> Env {
    let mut env: Env = std::env::vars_os()
        .filter(|(key, _)| key != "TERM" && keep(key))
        .collect();
    let term = std::env::var("TERM").ok().filter(|term| !term.is_empty());
    let mut set = |key: &str, value: &[u8]| {
        env.insert(key.into(), OsStr::from_bytes(value).into());
    };
    for item in session::login_environment(account, term.as_deref().or(default_term)) {
        if let Some((key, value)) = item.split_once('=') {
            set(key, value.as_bytes());
        }
    }
    if let Some(path) = config.path(path_items(account)) {
        set("PATH", path);
    }
    set("MAIL", format!("/var/mail/{}", account.name).as_bytes());
    env
}

/// The login.defs(5) items that set this account's PATH.
pub fn path_items(account: &Account) -> &'static [&'static str] {
    if account.uid == 0 {
        &["ENV_ROOTPATH", "ENV_SUPATH"]
    } else {
        &["ENV_PATH"]
    }
}

/// A login shell's own name starts with a dash.
pub fn arg0(shell: &OsStr, login: bool) -> OsString {
    let name = shell.as_bytes().rsplit(|&b| b == b'/').next();
    let dash: &[u8] = if login { b"-" } else { b"" };
    OsString::from_vec([dash, name.unwrap_or(b"sh")].concat())
}

impl Start<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.file);
        command
            .arg0(&self.arg0)
            .args(&self.args)
            .env_clear()
            .envs(&self.env);
        command
    }
    /// Returns only on failure, with the status a shell would report.
    fn replace(&self, mut command: Command) -> u8 {
        for &(limit, values) in self.limits {
            if let Err(e) = shell::set_limit(limit, values) {
                complain(self.name, &[b"restore limits: ", e.to_string().as_bytes()]);
                return 1;
            }
        }
        let entered = session::take_identity(self.account).and_then(|()| {
            bu_sys::replace_umask(self.umask);
            if self.enter_home {
                session::enter_home(self.account)?;
            }
            if let Some(greet) = self.greet {
                greet();
            }
            Ok(())
        });
        if let Err(why) = entered {
            complain(self.name, &[why.as_bytes()]);
            return 1;
        }
        let error = command.exec();
        let reason = bu_diag::file_error(&error);
        complain(
            self.name,
            &[
                b"failed to execute ",
                self.file.as_bytes(),
                b": ",
                reason.as_bytes(),
            ],
        );
        if error.kind() == io::ErrorKind::NotFound {
            127
        } else {
            126
        }
    }
    pub fn run(&self, session: Session) -> u8 {
        let result = match session {
            Session::Same => return self.replace(self.command()),
            Session::New => self.supervise(),
            Session::Pty => self.on_pty(),
        };
        result.unwrap_or_else(|e| {
            complain(self.name, &[e.to_string().as_bytes()]);
            1
        })
    }
    /// su(1): stay behind as the parent, pass the program's status on, and end
    /// it when su itself is told to end.
    fn supervise(&self) -> io::Result<u8> {
        let mut watched = SignalSet::default();
        for signal in ENDING {
            watched.insert(signal);
        }
        watched.insert(Signal::CHLD);
        // An inherited SIG_IGN would reap the child before its status is read.
        signal::sigaction(SIGCHLD, Some(&Sigaction::default_action()), None)?;
        let saved = watched.block()?;
        let mut command = self.command();
        launch::new_session(&mut command, false);
        let child = match shell::fork()? {
            Fork::Child => {
                let _ = saved.restore();
                std::process::exit(self.replace(command).into())
            }
            Fork::Parent(pid) => pid,
        };
        let mut ended_by = None;
        let mut kill_at: Option<Instant> = None;
        let status = loop {
            if let Some((_, status)) = shell::wait(child, false, false)? {
                break status;
            }
            let left = kill_at.map(|at| at.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                signal::kill(child, SIGKILL)?;
                kill_at = None;
                continue;
            }
            match launch::wait_signal(mask(), left) {
                Ok(Some(SIGCHLD) | None) => {}
                Ok(Some(sig)) => {
                    if ended_by.is_none() {
                        ended_by = Some(sig);
                        kill_at = Some(Instant::now() + GRACE);
                        signal::kill(child, SIGTERM)?;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        };
        match ended_by {
            Some(sig) => super::input::die(sig),
            None => Ok(code(status)),
        }
    }
    fn on_pty(&self) -> io::Result<u8> {
        let (master, slave) = bu_sys::process::terminal_pair()?;
        let outer = proxy::Outer::open(&master, &slave)?;
        // The account owns its terminal, as after a login.
        session::grant_terminal(std::os::fd::AsRawFd::as_raw_fd(&slave), self.account)
            .map_err(io::Error::other)?;
        let mut command = self.command();
        command
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        launch::new_session(&mut command, false);
        launch::controlling_stdout(&mut command);
        let child = match shell::fork()? {
            Fork::Child => {
                drop(master);
                std::process::exit(self.replace(command).into())
            }
            Fork::Parent(pid) => pid,
        };
        // An open slave here would hide its hangup.
        drop(command);
        let relayed = outer.relay(master, child);
        match relayed? {
            proxy::End::Exited(status) => Ok(code(status)),
            proxy::End::Signal(sig) => {
                stop(child)?;
                super::input::die(sig)
            }
        }
    }
}

const ENDING: [Signal; 3] = [Signal::INT, Signal::QUIT, Signal::TERM];
const GRACE: Duration = Duration::from_secs(2);

fn mask() -> u64 {
    [SIGINT, SIGQUIT, SIGTERM, SIGCHLD]
        .into_iter()
        .fold(0, |bits, sig| bits | signal::sigmask(sig))
}

/// SIGTERM, then SIGKILL after the grace period su(1) gives.
fn stop(child: i32) -> io::Result<()> {
    let mut set = SignalSet::default();
    set.insert(Signal::CHLD);
    set.block()?;
    signal::kill(child, SIGTERM)?;
    let end = Instant::now() + GRACE;
    while shell::wait(child, false, false)?.is_none() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            signal::kill(child, SIGKILL)?;
            shell::wait(child, true, false)?;
            break;
        }
        match launch::wait_signal(signal::sigmask(SIGCHLD), Some(left)) {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn code(status: ExitStatus) -> u8 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default()) as u8
}

/// Look up a group by name in `/etc/group`.
pub fn group(name: &OsStr) -> io::Result<Option<u32>> {
    Ok(super::database(&super::root().join("etc/group"))?
        .split(|&b| b == b'\n')
        .filter_map(accounts::parse::Group::parse)
        .find(|group| group.fields[0] == name.as_bytes())
        .map(|group| group.gid))
}
