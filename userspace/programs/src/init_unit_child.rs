//! What a new process of a unit does before its program runs: its account, its folders, its variables, its streams, and
//! what the kernel keeps it from, by systemd.exec(5).
//!
//! All of it is done in the child, so that no slow disk and no strange file holds up init, and the time that a start
//! may take holds for it too. The child tells init over a pipe what went wrong, one line for each: `F` and a text when
//! the program cannot run, `N` and a setting that does not hold on this machine, and `W` and a text for the log. The
//! pipe closes when the program begins.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fmt::Display;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use breenix_units::command::{self, Environment};
use breenix_units::manager::Launch;
use breenix_units::unit::{Exec, Home, Protection, Step, Stream, System, FOLDERS};
use libbreenix::process;
use libbreenix::signal::{self, Sigaction};
use libbreenix::ssh::account::{self, Account};


/// Where a program without a `/` in its name is looked for, and the first `PATH` of each.
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// The empty folder that stands in the place of one that a unit must not see. init makes it.
pub const NOTHING: &str = "/run/breenix/nothing";
/// Descriptors of init's go above this number until the program's own are in place.
const HIGH: u64 = 64;

const F_DUPFD_CLOEXEC: u64 = 1030;
const O_CLOEXEC: u64 = 0o2_000_000;
const O_NONBLOCK: u64 = 0o4_000;

#[cfg(target_arch = "x86_64")]
const PROCESSOR: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const PROCESSOR: u32 = 0xc000_00b7;

/// The exit status and the reason.
struct Wrong(i32, String);

trait OrExit<T> {
    fn or_exit(self, status: i32, what: impl Display) -> Result<T, Wrong>;
}

impl<T, E: Display> OrExit<T> for Result<T, E> {
    fn or_exit(self, status: i32, what: impl Display) -> Result<T, Wrong> {
        self.map_err(|why| Wrong(status, format!("{what}: {why}")))
    }
}

/// A system call by its name. No pointer in `args` may lead to memory that the call must not use.
pub fn call(name: &str, args: &[u64]) -> std::io::Result<u64> {
    let number = bu_calls::number(name).ok_or_else(|| std::io::Error::from_raw_os_error(38))?;
    let mut all = [0u64; 6];
    all[..args.len()].copy_from_slice(args);
    // SAFETY: the callers pass numbers, open descriptors, and pointers to values that live through the call.
    let result = unsafe { libbreenix::syscall::raw::syscall6(number.into(), all[0], all[1], all[2], all[3], all[4], all[5]) } as i64;
    if (-4095..0).contains(&result) { Err(std::io::Error::from_raw_os_error(-result as i32)) } else { Ok(result as u64) }
}

pub fn text(value: &str) -> std::io::Result<CString> {
    CString::new(value).map_err(std::io::Error::other)
}

fn at(value: &CString) -> u64 {
    value.as_ptr() as u64
}

/// The account of a name or of a number. A number needs no account.
pub fn account(name: &str) -> Result<Account, String> {
    let Ok(uid) = name.parse::<u32>() else { return account::read_account(Path::new("/"), name).map_err(|why| why.to_string()) };
    let named = row("/etc/passwd", 2, name).and_then(|row| account::read_account(Path::new("/"), row.first()?).ok());
    Ok(named.unwrap_or_else(|| Account {
        name: name.into(), uid, gid: uid, gecos: String::new(), home: "/".into(), shell: String::new(), groups: vec![uid],
    }))
}

/// The number of a group by its name, or the number itself.
pub fn group(name: &str) -> Option<u32> {
    name.parse().ok().or_else(|| row("/etc/group", 0, name)?.get(2)?.parse().ok())
}

/// The first row of a table with this word in this place.
fn row(table: &str, place: usize, word: &str) -> Option<Vec<String>> {
    let text = std::fs::read(table).ok()?;
    let rows = String::from_utf8_lossy(&text).lines().map(|line| line.split(':').map(String::from).collect::<Vec<_>>()).collect::<Vec<_>>();
    rows.into_iter().find(|row| row.get(place).is_some_and(|there| there == word))
}

/// What init has made for the process before the fork.
pub struct Given<'a> {
    /// The pipe that tells init how it goes.
    pub tell: OwnedFd,
    /// The pipes to the log, for the output and for the errors.
    pub logs: [Option<OwnedFd>; 2],
    /// The path for `$NOTIFY_SOCKET`.
    pub notify: &'a str,
}

/// Everything from the fork to the program. Only the program's end or a failure ends the process.
pub fn run(launch: &Launch, given: Given) -> ! {
    let tell = keep(given.tell.as_raw_fd()).unwrap_or(given.tell.as_raw_fd());
    let child = Child { launch, exec: launch.exec, tell };
    let Wrong(status, why) = child.go(given.logs, given.notify);
    child.tell('F', &why);
    process::exit(status)
}

/// The same descriptor with a high number, closed when the program begins.
fn keep(descriptor: i32) -> std::io::Result<i32> {
    call("fcntl", &[descriptor as u64, F_DUPFD_CLOEXEC, HIGH]).map(|high| high as i32)
}

struct Child<'a> {
    launch: &'a Launch<'a>,
    exec: &'a Exec,
    tell: i32,
}

impl Child<'_> {
    fn tell(&self, kind: char, text: &str) {
        let line = format!("{kind} {}\n", text.replace('\n', " "));
        let _ = call("write", &[self.tell as u64, line.as_ptr() as u64, line.len() as u64]);
    }

    fn go(&self, logs: [Option<OwnedFd>; 2], notify: &str) -> Wrong {
        match self.prepare(logs, notify) { Err(wrong) => wrong, Ok(wrong) => wrong }
    }

    /// Returns only when the program did not begin, and says why.
    fn prepare(&self, logs: [Option<OwnedFd>; 2], notify: &str) -> Result<Wrong, Wrong> {
        let (launch, exec) = (self.launch, self.exec);
        // Before anything else, so that init finds this process and all that come from it.
        process::set_login_tag(launch.tag).map_err(|e| Wrong(219, format!("cannot mark the process: {e:?}")))?;
        super::default_signals();
        if !exec.keep_sigpipe { let _ = signal::sigaction(13, Some(&Sigaction { handler: 1, ..Sigaction::default() }), None); }
        process::setsid().map_err(|e| Wrong(220, format!("setsid: {e:?}")))?;
        let mut passed = Vec::new();
        for (descriptor, name) in &launch.sockets { passed.push((keep(*descriptor).or_exit(202, "sockets")?, name.clone())); }
        let start = launch.step == Step::Start;
        if let Some(connection) = launch.connection.filter(|_| start) { passed.push((keep(connection).or_exit(202, "connection")?, "connection".into())); }
        let logs = logs.map(|log| log.and_then(|log| keep(log.as_raw_fd()).ok()));

        let own = self.account()?;
        // What runs with a `+` has all rights, and what runs with a `!` has all but the ones that a unit takes.
        let becomes = own.as_ref().filter(|_| !launch.command.full && !launch.command.elevated);
        let folders = self.folders(own.as_ref())?;
        let environment = self.environment(own.as_ref(), &folders, &passed, notify)?;
        self.streams(&passed, logs)?;
        self.tune()?;
        let none = Protection::default();
        let has = if launch.command.full { &none } else { &exec.protection };
        let root = exec.root.as_deref().filter(|_| !launch.command.full);
        self.confine(root, has, &folders)?;
        call("umask", &[exec.umask.into()]).or_exit(1, "umask")?;

        let (words, missing) = launch.command.arguments(&environment);
        for name in missing { self.tell('W', &format!("Referenced but unset environment variable evaluates to an empty string: {name}")); }
        let path = self.program()?;
        let words = words.iter().map(|word| text(word)).collect::<Result<Vec<_>, _>>().or_exit(203, "arguments")?;
        let variables = environment.iter().map(|(name, value)| text(&format!("{name}={value}"))).collect::<Result<Vec<_>, _>>().or_exit(203, "environment")?;

        let bounding = self.bound(has)?;
        let uid = becomes.map_or(0, |account| account.uid);
        if has.ambient != 0 && uid != 0 { call("prctl", &[8, 1]).or_exit(218, "capabilities")?; }
        if let Some(account) = becomes {
            account::become_account(account, &mut super::System).map_err(|why| Wrong(if account.uid == 0 { 216 } else { 217 }, why.to_string()))?;
        }
        if has.ambient != 0 { ambient(has.ambient, uid != 0).or_exit(218, "AmbientCapabilities=")?; }
        self.enter_folder(own.as_ref())?;
        let filter = self.filter(has);
        // Who is not root, or lacks CAP_SYS_ADMIN, may only take a filter that no later program gets rid of.
        let bare = uid != 0 || bounding & 1 << 21 == 0;
        if has.no_new_privileges || !filter.is_empty() && bare { call("prctl", &[38, 1]).or_exit(227, "NoNewPrivileges=")?; }

        for (index, (descriptor, _)) in passed.iter().enumerate() {
            let number = 3 + index as u64;
            call("dup3", &[*descriptor as u64, number, 0]).or_exit(202, "sockets")?;
            // These wait for init with O_NONBLOCK, and services expect what socket(2) gives them.
            let flags = call("fcntl", &[number, 3]).or_exit(202, "sockets")?;
            call("fcntl", &[number, 4, flags & !O_NONBLOCK]).or_exit(202, "sockets")?;
        }
        let path = text(&path).or_exit(203, "program")?;
        let pointers = |all: &[CString]| all.iter().map(at).chain([0]).collect::<Vec<u64>>();
        let (words, variables) = (pointers(&words), pointers(&variables));
        if !filter.is_empty() { install(&filter).or_exit(228, "SystemCallFilter= or another filter")?; }
        let why = call("execve", &[at(&path), words.as_ptr() as u64, variables.as_ptr() as u64]);
        Ok(Wrong(203, format!("Failed to execute {}: {}", path.to_string_lossy(), why.err().map_or(String::new(), |why| why.to_string()))))
    }

    /// Whose the process is to be, or none for init's own account.
    fn account(&self) -> Result<Option<Account>, Wrong> {
        let exec = self.exec;
        if exec.user.is_none() && exec.group.is_none() && exec.supplementary.is_empty() { return Ok(None); }
        let mut own = account(exec.user.as_deref().unwrap_or("root")).or_exit(217, "Failed to determine user credentials")?;
        if let Some(name) = &exec.group {
            // It takes the place of the account's own.
            own.groups.retain(|gid| *gid != own.gid);
            own.gid = group(name).ok_or_else(|| Wrong(216, format!("Failed to determine group credentials: no group '{name}'")))?;
            own.groups.push(own.gid);
        }
        for name in &exec.supplementary {
            own.groups.push(group(name).ok_or_else(|| Wrong(216, format!("Failed to determine supplementary groups: no group '{name}'")))?);
        }
        own.groups.sort_unstable();
        own.groups.dedup();
        Ok(Some(own))
    }

    /// Make the folders of `RuntimeDirectory=` and the others, and say where they are.
    fn folders(&self, own: Option<&Account>) -> Result<[Vec<String>; 5], Wrong> {
        const STATUS: [i32; 5] = [233, 238, 239, 240, 241];
        let mut made: [Vec<String>; 5] = Default::default();
        for (index, (key, base, _)) in FOLDERS.iter().enumerate() {
            // What configures a service is not the service's to change.
            let owner = own.filter(|own| (own.uid, own.gid) != (0, 0) && index != 4).map(|own| (own.uid, own.gid));
            for path in &self.exec.folders[index] {
                make_folder(base, path, self.exec.folder_modes[index], owner).or_exit(STATUS[index], format!("{key}={path}"))?;
                made[index].push(format!("{base}/{path}"));
            }
            made[index].sort();
        }
        Ok(made)
    }

    fn environment(&self, own: Option<&Account>, folders: &[Vec<String>; 5], passed: &[(i32, String)], notify: &str) -> Result<Environment, Wrong> {
        let (launch, exec) = (self.launch, self.exec);
        let mut all: BTreeMap<String, String> = BTreeMap::from([("PATH".into(), PATH.into())]);
        let mut put = |name: &str, value: String| { all.insert(name.into(), value); };
        let pid = process::getpid().map_or(0, |pid| pid.raw());
        for name in &exec.pass { if let Ok(value) = std::env::var(name) { put(name, value); } }
        for (name, value) in &launch.environment { put(name, value.clone()); }
        put("SYSTEMD_EXEC_PID", pid.to_string());
        if let Some(own) = own.filter(|_| exec.user.is_some()) {
            put("USER", own.name.clone());
            put("LOGNAME", own.name.clone());
            put("HOME", own.home.clone());
            if !own.shell.is_empty() && !["nologin", "false"].iter().any(|end| own.shell.ends_with(end)) { put("SHELL", own.shell.clone()); }
        }
        for (paths, (_, _, name)) in folders.iter().zip(FOLDERS) { if !paths.is_empty() { put(name, paths.join(":")); } }
        if launch.notify { put("NOTIFY_SOCKET", notify.into()); }
        if launch.watchdog > 0 {
            put("WATCHDOG_PID", pid.to_string());
            put("WATCHDOG_USEC", launch.watchdog.to_string());
        }
        if !passed.is_empty() {
            put("LISTEN_PID", pid.to_string());
            put("LISTEN_FDS", passed.len().to_string());
            put("LISTEN_FDNAMES", passed.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>().join(":"));
        }
        for (name, value) in &exec.environment { put(name, value.clone()); }
        for (path, optional) in &exec.environment_files {
            match read_small(path) {
                Ok(text) => for (name, value) in command::environment_file(&text) { put(&name, value); },
                Err(_) if *optional => {}
                Err(why) => return Err(Wrong(1, format!("Failed to load environment files: {path}: {why}"))),
            }
        }
        for word in &exec.unset {
            // With a value, only that value goes.
            let (name, value) = word.split_once('=').map_or((word.as_str(), None), |(name, value)| (name, Some(value)));
            if value.is_none_or(|value| all.get(name).is_some_and(|there| there == value)) { all.remove(name); }
        }
        Ok(all)
    }

    /// The descriptors 0, 1, and 2.
    fn streams(&self, passed: &[(i32, String)], logs: [Option<i32>; 2]) -> Result<(), Wrong> {
        const STATUS: [i32; 3] = [208, 209, 222];
        let exec = self.exec;
        let from = [Some(&exec.input), Some(output(exec)), exec.error.as_ref()];
        let names = ["stdin", "stdout", "stderr"];
        let mut before = -1;
        for (index, stream) in from.into_iter().enumerate() {
            let wrong = |why: std::io::Error| Wrong(STATUS[index], format!("Failed to set up standard {}: {why}", ["input", "output", "error"][index]));
            let open = |path: &str, flags: u64| {
                let path = text(path)?;
                let opened = call("openat", &[-100i64 as u64, at(&path), flags | O_CLOEXEC | 0o400, 0o666])?;
                let high = keep(opened as i32);
                let _ = call("close", &[opened]);
                high
            };
            let absent = || std::io::Error::other("no such socket is passed");
            let descriptor = match stream.unwrap_or(&Stream::Inherit) {
                Stream::Null => open("/dev/null", if index == 0 { 0 } else { 1 }),
                Stream::Log(_) => index.checked_sub(1).and_then(|at| logs[at]).ok_or_else(|| std::io::Error::other("no log")),
                Stream::Inherit => Ok(before),
                Stream::Tty => {
                    let tty = open(exec.tty.as_deref().unwrap_or("/dev/console"), 2);
                    // Without it the terminal is still there to read and write.
                    if let Ok(tty) = &tty { let _ = call("ioctl", &[*tty as u64, 0x540e, 0]); }
                    tty
                }
                Stream::Socket => passed.first().map(|(descriptor, _)| *descriptor).ok_or_else(absent),
                Stream::Named(name) => {
                    let name = if name.is_empty() { names[index] } else { name };
                    passed.iter().find(|(_, known)| known == name).map(|(descriptor, _)| *descriptor).ok_or_else(absent)
                }
                Stream::File(path) if index == 0 => open(path, 0),
                Stream::File(path) => open(path, 0o101),
                Stream::Append(path) => open(path, 0o2101),
                Stream::Truncate(path) => open(path, 0o1101),
                Stream::Data(data) => data_pipe(data),
            }.map_err(wrong)?;
            before = descriptor;
            call("dup3", &[descriptor as u64, index as u64, 0]).map_err(wrong)?;
        }
        Ok(())
    }

    /// Limits, and how the processor is shared.
    fn tune(&self) -> Result<(), Wrong> {
        let exec = self.exec;
        for (kind, (soft, hard)) in &exec.limits {
            let limit = [*soft, *hard];
            call("prlimit64", &[0, u64::from(*kind), limit.as_ptr() as u64, 0]).or_exit(205, format!("limit {kind}"))?;
        }
        if let Some(adjust) = exec.oom { std::fs::write("/proc/self/oom_score_adj", adjust.to_string()).or_exit(206, "OOMScoreAdjust=")?; }
        if !exec.processors.is_empty() {
            let mut set = [0u64; 16];
            for processor in &exec.processors { set[processor / 64] |= 1 << (processor % 64); }
            call("sched_setaffinity", &[0, 128, set.as_ptr() as u64]).or_exit(215, "CPUAffinity=")?;
        }
        if let Some(nice) = exec.nice { call("setpriority", &[0, 0, nice as i64 as u64]).or_exit(201, "Nice=")?; }
        if exec.policy.is_some() || exec.priority.is_some() {
            let policy = exec.policy.unwrap_or(0);
            let priority = exec.priority.unwrap_or(i32::from(matches!(policy, 1 | 2)));
            call("sched_setscheduler", &[0, policy as u64, &raw const priority as u64]).or_exit(214, "CPUSchedulingPolicy=")?;
        }
        Ok(())
    }

    /// The file of the program, as the process sees it.
    fn program(&self) -> Result<String, Wrong> {
        let name = &self.launch.command.path;
        if name.contains('/') { return Ok(name.clone()); }
        let is_program = |path: &String| std::fs::metadata(path).is_ok_and(|file| file.is_file() && file.mode() & 0o111 != 0);
        PATH.split(':').map(|folder| format!("{folder}/{name}")).find(is_program)
            .ok_or_else(|| Wrong(203, format!("Failed to locate executable {name}: No such file or directory")))
    }

    fn enter_folder(&self, own: Option<&Account>) -> Result<(), Wrong> {
        let (path, optional) = match &self.exec.working {
            None => ("/", false),
            Some((path, optional)) if path == "~" => (own.map_or("/root", |own| own.home.as_str()), *optional),
            Some((path, optional)) => (path.as_str(), *optional),
        };
        match std::env::set_current_dir(path) {
            Err(why) if !optional => Err(Wrong(200, format!("Changing to the requested working directory failed: {path}: {why}"))),
            Err(_) => std::env::set_current_dir("/").or_exit(200, "/"),
            Ok(()) => Ok(()),
        }
    }

    /// Drop from the bounding set what the unit must never get, and give what stays.
    fn bound(&self, has: &Protection) -> Result<u64, Wrong> {
        let mut stays = has.bounding.unwrap_or(u64::MAX);
        if has.clock { stays &= !(1 << 25 | 1 << 35); }
        if has.modules { stays &= !(1 << 16); }
        for bit in (0..breenix_units::unit::CAPABILITIES.len() as u64).filter(|bit| stays & 1 << bit == 0) {
            match call("prctl", &[24, bit]) {
                // The kernel has no such capability to give.
                Err(why) if why.raw_os_error() == Some(22) => {}
                result => { result.or_exit(218, "CapabilityBoundingSet=")?; }
            }
        }
        Ok(stays)
    }

    // The view of the files

    /// Have mounts and other names of the process's own, and what the unit must not see or change out of its way.
    fn confine(&self, root: Option<&str>, has: &Protection, folders: &[Vec<String>; 5]) -> Result<(), Wrong> {
        let (new_mounts, new_names, new_ipc) = (0x2_0000, 0x400_0000, 0x800_0000);
        if has.hostname { call("unshare", &[new_names]).or_exit(226, "ProtectHostname=")?; }
        if has.private_ipc { call("unshare", &[new_ipc]).or_exit(226, "PrivateIPC=")?; }
        let mounts = has.private_tmp || has.system != System::No || has.home != Home::No || has.modules
            || !(has.read_only.is_empty() && has.read_write.is_empty() && has.inaccessible.is_empty() && has.binds.is_empty() && has.empty.is_empty());
        if mounts {
            call("unshare", &[new_mounts]).or_exit(226, "a view of the files")?;
            mount("none", "/", "", MS_REC | MS_PRIVATE, "").or_exit(226, "a view of the files")?;
            self.view(root.unwrap_or(""), has, folders)?;
        }
        if let Some(root) = root {
            let path = text(root).or_exit(210, "RootDirectory=")?;
            call("chroot", &[at(&path)]).or_exit(210, format!("RootDirectory={root}"))?;
            std::env::set_current_dir("/").or_exit(210, "RootDirectory=")?;
        }
        Ok(())
    }

    fn view(&self, root: &str, has: &Protection, folders: &[Vec<String>; 5]) -> Result<(), Wrong> {
        let inside = |path: &str| if root.is_empty() { path.to_string() } else { format!("{root}{path}").trim_end_matches('/').to_string() };
        let is_folder = |path: &str| std::fs::metadata(path).map(|file| file.is_dir());
        // Whether nothing can be written, by folder. The one that is named most closely counts.
        let mut rules: BTreeMap<String, bool> = BTreeMap::new();
        let mut hidden: BTreeSet<String> = BTreeSet::new();
        let make = |path: &str| std::fs::create_dir_all(path).or_exit(226, path);

        for (from, to, optional, read_only) in &has.binds {
            let to = inside(to);
            match is_folder(from) {
                Err(_) if *optional => continue,
                Err(why) => return Err(Wrong(226, format!("BindPaths={from}: {why}"))),
                Ok(false) => return Err(Wrong(226, format!("BindPaths={from}: only a folder can be bound here"))),
                Ok(true) => {}
            }
            make(&to)?;
            mount(from, &to, "", MS_BIND | MS_REC, "").or_exit(226, format!("BindPaths={from}"))?;
            if *read_only { rules.insert(to, true); }
        }
        let empty = |path: &str| -> Result<(), Wrong> {
            make(path)?;
            mount("tmpfs", path, "tmpfs", MS_NOSUID | MS_NODEV, "mode=0755").or_exit(226, path)
        };
        for (path, read_only) in &has.empty {
            let path = inside(path);
            empty(&path)?;
            if *read_only { rules.insert(path, true); }
        }
        if has.private_tmp {
            let invocation = self.launch.environment.iter().find(|(name, _)| name == "INVOCATION_ID").map_or("", |(_, value)| value);
            for base in PRIVATE {
                let own = private_folder(base, invocation).or_exit(226, format!("PrivateTmp=: {base}"))?;
                let to = inside(base);
                make(&to)?;
                mount(&own, &to, "", MS_BIND, "").or_exit(226, "PrivateTmp=")?;
                rules.insert(to, false);
            }
        }
        for home in ["/home", "/root", "/run/user"].map(inside) {
            if !is_folder(&home).unwrap_or(false) { continue; }
            match has.home {
                Home::No => {}
                Home::Yes => { hidden.insert(home); }
                Home::ReadOnly => { rules.insert(home, true); }
                Home::Tmpfs => { empty(&home)?; rules.insert(home, true); }
            }
        }
        if has.modules { hidden.extend([inside("/usr/lib/modules"), inside("/lib/modules")].into_iter().filter(|path| is_folder(path).unwrap_or(false))); }
        let system: &[&str] = match has.system {
            System::No => &[],
            System::Yes => &["/usr", "/bin", "/sbin", "/lib", "/boot", "/efi"],
            System::Full => &["/usr", "/bin", "/sbin", "/lib", "/boot", "/efi", "/etc"],
            System::Strict => &["/"],
        };
        for path in system {
            // A link to a folder that is protected needs no rule of its own.
            let path = if *path == "/" { root_of(root) } else { inside(path) };
            if std::fs::symlink_metadata(&path).is_ok_and(|file| file.is_dir()) { rules.entry(path).or_insert(true); }
        }
        if has.system == System::Strict {
            for path in ["/dev", "/proc", "/sys"].map(inside) { if is_folder(&path).unwrap_or(false) { rules.entry(path).or_insert(false); } }
        }
        for (key, list, read_only) in [("ReadOnlyPaths", &has.read_only, true), ("ReadWritePaths", &has.read_write, false)] {
            for (path, optional) in list {
                let path = if path == "/" { root_of(root) } else { inside(path) };
                match is_folder(&path) {
                    Ok(true) => { rules.insert(path, read_only); }
                    // The kernel binds folders only. A file has the rule of its folder.
                    Ok(false) => if ruled(&rules, &path).unwrap_or(false) != read_only { self.tell('N', key); },
                    Err(_) if *optional => {}
                    Err(why) => return Err(Wrong(226, format!("{key}={path}: {why}"))),
                }
            }
        }
        for path in folders.iter().flatten() { rules.insert(inside(path), false); }
        for (path, optional) in &has.inaccessible {
            let path = inside(path);
            match is_folder(&path) {
                Ok(true) => { hidden.insert(path); }
                Ok(false) => self.tell('N', "InaccessiblePaths"),
                Err(_) if *optional => {}
                Err(why) => return Err(Wrong(226, format!("InaccessiblePaths={path}: {why}"))),
            }
        }

        // Each folder with a rule is a mount of its own, whose flags can differ from those of the folder around it.
        for path in rules.keys().filter(|path| path.as_str() != "/") {
            if is_folder(path).unwrap_or(false) { mount(path, path, "", MS_BIND | MS_REC, "").or_exit(226, path)?; }
        }
        if rules.values().any(|read_only| *read_only) {
            for (point, flags) in mounts().or_exit(226, "mounts")? {
                if flags & MS_RDONLY != 0 || ruled(&rules, &point) != Some(true) { continue; }
                mount("none", &point, "", MS_REMOUNT | MS_BIND | MS_RDONLY | flags, "").or_exit(226, &point)?;
            }
            // The rules have to hold, or the program does not run.
            let writable = mounts().or_exit(226, "mounts")?.into_iter().find(|(point, flags)| flags & MS_RDONLY == 0 && ruled(&rules, point) == Some(true));
            if let Some((point, _)) = writable { return Err(Wrong(226, format!("{point} can still be written"))); }
        }
        for path in &hidden { mount(NOTHING, path, "", MS_BIND, "").or_exit(226, path)?; }
        Ok(())
    }

    // The filter of system calls

    fn filter(&self, has: &Protection) -> Vec<Rule> {
        let mut rules = Vec::new();
        let mut on = |name: &str, body: &[Rule]| {
            // Each body ends with the number of the call in the register again.
            let Some(number) = bu_calls::number(name) else { return };
            rules.push(Rule(JEQ, 0, body.len() as u8 + 1, number));
            rules.extend_from_slice(body);
            rules.push(CALL);
        };
        const NO: Rule = refuse(1);
        const ABSENT: Rule = refuse(38);
        if let Some((allowed, families)) = &has.families {
            let mut body = vec![argument(0)];
            for (index, family) in families.iter().enumerate() {
                // One that is allowed goes on with the other rules, behind the refusal.
                if *allowed { body.push(Rule(JEQ, (families.len() - index) as u8, 0, *family)); }
                else { body.extend([Rule(JEQ, 0, 1, *family), refuse(97)]); }
            }
            if *allowed { body.push(refuse(97)); }
            on("socket", &body);
        }
        if has.namespaces != 0 {
            let mask = has.namespaces as u32;
            // The lowest bits of clone(2) are a signal.
            on("clone", &[argument(0), Rule(JSET, 0, 1, mask & !0xff), NO]);
            on("clone3", &[ABSENT]);
            on("unshare", &[argument(0), Rule(JSET, 0, 1, mask), NO]);
            on("setns", &[argument(1), Rule(JEQ, 1, 0, 0), Rule(JSET, 0, 1, mask), NO]);
        }
        if has.realtime {
            on("sched_setscheduler", &[argument(1), Rule(AND, 0, 0, !0x4000_0000), Rule(JEQ, 3, 0, 0), Rule(JEQ, 2, 0, 3), Rule(JEQ, 1, 0, 5), NO]);
            on("sched_setattr", &[NO]);
        }
        if has.personality { on("personality", &[argument(0), Rule(JEQ, 2, 0, u32::MAX), Rule(JEQ, 1, 0, 0), NO]); }
        if has.write_execute {
            on("mmap", &[argument(2), Rule(AND, 0, 0, 6), Rule(JEQ, 0, 1, 6), NO]);
            for name in ["mprotect", "pkey_mprotect"] { on(name, &[argument(2), Rule(JSET, 0, 1, 4), NO]); }
            on("shmat", &[argument(2), Rule(JSET, 0, 1, 0o100_000), NO]);
        }
        if has.set_user_id {
            for (name, mode) in [("chmod", 1), ("fchmod", 1), ("fchmodat", 2), ("fchmodat2", 2), ("mkdir", 1), ("mkdirat", 2), ("mknod", 1), ("mknodat", 2), ("creat", 1)] {
                on(name, &[argument(mode), Rule(JSET, 0, 1, 0o6000), NO]);
            }
            // The mode says something only when the call can make a file.
            for (name, flags) in [("open", 1), ("openat", 2)] {
                on(name, &[argument(flags), Rule(JSET, 0, 3, 0o20_000_100), argument(flags + 1), Rule(JSET, 0, 1, 0o6000), NO]);
            }
            on("openat2", &[ABSENT]);
        }
        if has.clock { for name in ["settimeofday", "clock_settime", "adjtimex", "clock_adjtime"] { on(name, &[NO]); } }
        if has.modules { for name in ["init_module", "finit_module", "delete_module"] { on(name, &[NO]); } }
        if has.hostname { for name in ["sethostname", "setdomainname"] { on(name, &[NO]); } }
        let action = has.call_error.map_or(KILL, refuse);
        let mut end = ALLOW;
        if let Some((allowed, names)) = &has.calls {
            // Without these no program begins and ends.
            const ALWAYS: [&str; 12] = ["execve", "exit", "exit_group", "getrlimit", "rt_sigreturn", "sigreturn", "restart_syscall", "clock_gettime",
                "clock_getres", "gettimeofday", "nanosleep", "clock_nanosleep"];
            let always = ALWAYS.into_iter().filter(|_| *allowed);
            for name in names.iter().map(String::as_str).chain(always) {
                match bu_calls::number(name) {
                    Some(number) => rules.extend([Rule(JEQ, 0, 1, number), if *allowed { ALLOW } else { action }]),
                    None if ALWAYS.contains(&name) => {}
                    None => self.tell('W', &format!("SystemCallFilter=: this machine has no system call {name}")),
                }
            }
            if *allowed { end = action; }
        }
        if rules.is_empty() && !has.native_calls && has.calls.is_none() { return rules; }
        // Numbers mean something else to programs of another processor.
        let mut all = vec![Rule(LOAD, 0, 0, 4), Rule(JEQ, 1, 0, PROCESSOR), action, CALL];
        all.append(&mut rules);
        all.push(end);
        all
    }
}

/// Where the output of a program goes when its unit does not say it.
pub fn output(exec: &Exec) -> &Stream {
    let own = matches!(exec.input, Stream::Tty | Stream::Socket | Stream::Named(_));
    exec.output.as_ref().unwrap_or(if own { &Stream::Inherit } else { &Stream::Log(false) })
}

/// One instruction of a filter: what it does, two jumps, and a value, by seccomp(2).
#[repr(C)]
#[derive(Clone, Copy)]
struct Instruction { code: u16, jump_true: u8, jump_false: u8, value: u32 }

#[derive(Clone, Copy)]
struct Rule(u16, u8, u8, u32);

const LOAD: u16 = 0x20;
const JEQ: u16 = 0x15;
const JSET: u16 = 0x45;
const AND: u16 = 0x54;
const RETURN: u16 = 0x06;
/// The number of the call.
const CALL: Rule = Rule(LOAD, 0, 0, 0);
const ALLOW: Rule = Rule(RETURN, 0, 0, 0x7fff_0000);
const KILL: Rule = Rule(RETURN, 0, 0, 0x8000_0000);

const fn refuse(error: i32) -> Rule {
    Rule(RETURN, 0, 0, 0x0005_0000 | error as u32)
}

/// The low half of an argument. All that the rules look at are ints or flags below it.
const fn argument(number: u32) -> Rule {
    Rule(LOAD, 0, 0, 16 + 8 * number)
}

fn install(rules: &[Rule]) -> std::io::Result<()> {
    #[repr(C)]
    struct Program { length: u16, rules: *const Instruction }
    let rules: Vec<Instruction> = rules.iter().map(|&Rule(code, jump_true, jump_false, value)| Instruction { code, jump_true, jump_false, value }).collect();
    let program = Program { length: rules.len().try_into().map_err(std::io::Error::other)?, rules: rules.as_ptr() };
    call("seccomp", &[1, 0, &raw const program as u64]).map(|_| ())
}

/// Give capabilities to a program that is not root's, by capabilities(7).
fn ambient(set: u64, only: bool) -> std::io::Result<()> {
    let header = [0x2008_0522u32, 0];
    let mut data = [[0u32; 3]; 2];
    call("capget", &[header.as_ptr() as u64, data.as_mut_ptr() as u64])?;
    for (half, words) in data.iter_mut().enumerate() {
        let set = (set >> (32 * half)) as u32;
        // Effective, permitted, and inheritable.
        *words = if only { [set; 3] } else { [words[0], words[1], words[2] | set] };
    }
    call("capset", &[header.as_ptr() as u64, data.as_ptr() as u64])?;
    for bit in (0..64).filter(|bit| set & 1 << bit != 0) { call("prctl", &[47, 2, bit, 0, 0])?; }
    Ok(())
}

const MS_RDONLY: u64 = 1;
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_REMOUNT: u64 = 0x20;
const MS_BIND: u64 = 0x1000;
const MS_REC: u64 = 0x4000;
const MS_PRIVATE: u64 = 0x4_0000;

fn mount(from: &str, to: &str, kind: &str, flags: u64, data: &str) -> std::io::Result<()> {
    let (from, to, kind, data) = (text(from)?, text(to)?, text(kind)?, text(data)?);
    call("mount", &[at(&from), at(&to), at(&kind), flags, at(&data)]).map(|_| ())
}

fn root_of(root: &str) -> String {
    if root.is_empty() { "/".into() } else { root.trim_end_matches('/').into() }
}

/// What the closest folder around `path` says.
fn ruled(rules: &BTreeMap<String, bool>, path: &str) -> Option<bool> {
    let mut near = Some(Path::new(path));
    while let Some(path) = near {
        if let Some(read_only) = path.to_str().and_then(|path| rules.get(path)) { return Some(*read_only); }
        near = path.parent();
    }
    None
}

/// The folders where mounts are, with the flags of the one on top.
fn mounts() -> std::io::Result<BTreeMap<String, u64>> {
    let table = std::fs::read("/proc/self/mounts")?;
    let mut all = BTreeMap::new();
    for line in String::from_utf8_lossy(&table).lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let [_, point, _, options, ..] = words[..] else { continue };
        let flags = options.split(',').map(|option| match option {
            "ro" => MS_RDONLY, "nosuid" => MS_NOSUID, "nodev" => MS_NODEV, "noexec" => 8, "noatime" => 0x400, "nodiratime" => 0x800, "relatime" => 0x20_0000, _ => 0,
        }).fold(0, |all, flag| all | flag);
        let point = point.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\");
        all.insert(point, flags);
    }
    Ok(all)
}

/// The two folders that `PrivateTmp=` replaces.
pub const PRIVATE: [&str; 2] = ["/tmp", "/var/tmp"];

/// The outer one of the folders of one run, below `base`. Nobody but root can enter it.
pub fn private_name(base: &str, invocation: &str) -> String {
    format!("{base}/breenix-private-{invocation}")
}

fn private_folder(base: &str, invocation: &str) -> std::io::Result<String> {
    let outer = private_name(base, invocation);
    match std::fs::DirBuilder::new().mode(0o700).create(&outer) {
        Err(why) if why.kind() != std::io::ErrorKind::AlreadyExists => return Err(why),
        _ => {}
    }
    // Anybody can make a folder there, but not one of root's.
    let there = std::fs::symlink_metadata(&outer)?;
    if !there.is_dir() || there.uid() != 0 || there.mode() & 0o077 != 0 { return Err(std::io::Error::other(format!("{outer} is not init's"))); }
    let inner = format!("{outer}/tmp");
    match std::fs::create_dir(&inner) {
        Ok(()) => std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o1777))?,
        Err(why) if why.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(why) => return Err(why),
    }
    Ok(inner)
}

/// A pipe that has all of `data` in it already.
fn data_pipe(data: &[u8]) -> std::io::Result<i32> {
    let mut ends = [0i32; 2];
    call("pipe2", &[ends.as_mut_ptr() as u64, O_CLOEXEC | O_NONBLOCK])?;
    let [read, write] = ends;
    let written = call("write", &[write as u64, data.as_ptr() as u64, data.len() as u64]);
    let _ = call("close", &[write as u64]);
    if !data.is_empty() && written? != data.len() as u64 { return Err(std::io::Error::other("the text is longer than a pipe holds")); }
    let _ = call("fcntl", &[read as u64, 4, 0]);
    let high = keep(read);
    let _ = call("close", &[read as u64]);
    high
}

/// A file of settings, which is short.
pub fn read_small(path: &str) -> std::io::Result<String> {
    let file = std::fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK as i32).open(path)?;
    if !file.metadata()?.is_file() { return Err(std::io::Error::other("not a file")); }
    let mut text = Vec::new();
    file.take(1 << 20).read_to_end(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Have the folder `path` below `base` with its mode, and make it and all in it `owner`'s. A folder on the way can
/// belong to a service, which could put a link there, so each step goes from an open folder to the next. A link counts
/// only where nobody but root can make one.
fn make_folder(base: &str, path: &str, mode: u32, owner: Option<(u32, u32)>) -> std::io::Result<()> {
    if !Path::new(base).is_dir() { std::fs::create_dir_all(base)?; }
    let mut folder = open_folder(None, base, true)?;
    let parts: Vec<&str> = path.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let name = text(part)?;
        let made = call("mkdirat", &[folder.as_raw_fd() as u64, at(&name), if last { mode.into() } else { 0o755 }]);
        if let Err(why) = &made { if why.kind() != std::io::ErrorKind::AlreadyExists { return Err(std::io::Error::from_raw_os_error(why.raw_os_error().unwrap_or(5))); } }
        let around = folder.metadata()?;
        let safe = around.uid() == 0 && around.mode() & 0o022 == 0;
        folder = open_folder(Some(&folder), part, safe)?;
    }
    folder.set_permissions(std::fs::Permissions::from_mode(mode))?;
    let now = folder.metadata()?;
    let Some((uid, gid)) = owner.filter(|&owner| owner != (now.uid(), now.gid())) else { return Ok(()) };
    give(&folder, uid, gid, 0)?;
    // A new owner takes these bits away from some files.
    folder.set_permissions(std::fs::Permissions::from_mode(mode))
}

fn open_folder(around: Option<&std::fs::File>, name: &str, links: bool) -> std::io::Result<std::fs::File> {
    let name = text(name)?;
    let flags = O_CLOEXEC | u64::from(libbreenix::fs::O_DIRECTORY | if links { 0 } else { libbreenix::fs::O_NOFOLLOW });
    let opened = call("openat", &[around.map_or(-100i64 as u64, |around| around.as_raw_fd() as u64), at(&name), flags, 0])?;
    // SAFETY: the call has just made this descriptor.
    Ok(unsafe { std::fs::File::from_raw_fd(opened as i32) })
}

/// Give a folder and everything in it to an account. No link is followed.
fn give(folder: &std::fs::File, uid: u32, gid: u32, depth: usize) -> std::io::Result<()> {
    let own = folder.as_raw_fd();
    if depth < 128 {
        for entry in std::fs::read_dir(PathBuf::from(format!("/proc/self/fd/{own}")))? {
            let entry = entry?;
            let name = CString::new(entry.file_name().as_bytes()).map_err(std::io::Error::other)?;
            // Without following: AT_SYMLINK_NOFOLLOW.
            call("fchownat", &[own as u64, at(&name), uid.into(), gid.into(), 0x100])?;
            if entry.file_type()?.is_dir() {
                if let Some(name) = entry.file_name().to_str() { give(&open_folder(Some(folder), name, false)?, uid, gid, depth + 1)?; }
            }
        }
    }
    call("fchown", &[own as u64, uid.into(), gid.into()]).map(|_| ())
}
