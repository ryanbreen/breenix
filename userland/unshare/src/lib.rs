//! unshare(1): run a program in new namespaces.
//!
//! The options, their effects, and the messages follow util-linux 2.41.5's
//! unshare(1) manual and its behavior as a black box. The kernel interfaces
//! are unshare(2), namespaces(7), user_namespaces(7), time_namespaces(7), and
//! mount(2).
//!
//! A file that keeps a namespace, and a map of a range of IDs, have to be made
//! from outside the new namespaces. A helper process, forked before
//! unshare(2), makes them.
#![forbid(unsafe_code)]
mod map;

use bu_intarg::{decimal, message};
use bu_opt::{Arg::*, OptionValue, Spec};
use bu_privilege::{Accounts, User};
use bu_sys::{namespace::*, shell::Fork, Signal, SignalSet};
use map::{Range, Request};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{ExitCode, ExitStatus},
};

const NAME: &str = "unshare";

/// Only the long form of a namespace's option takes a file, so that short
/// options combine.
const TABLE: &[Spec] = &[
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
    Spec::new("mount", None, Optional),
    Spec::short_only("mount", 'm'),
    Spec::new("uts", None, Optional),
    Spec::short_only("uts", 'u'),
    Spec::new("ipc", None, Optional),
    Spec::short_only("ipc", 'i'),
    Spec::new("net", None, Optional),
    Spec::short_only("net", 'n'),
    Spec::new("pid", None, Optional),
    Spec::short_only("pid", 'p'),
    Spec::new("user", None, Optional),
    Spec::short_only("user", 'U'),
    Spec::new("cgroup", None, Optional),
    Spec::short_only("cgroup", 'C'),
    Spec::new("time", None, Optional),
    Spec::short_only("time", 'T'),
    Spec::new("fork", Some('f'), Flag),
    Spec::new("kill-child", None, Optional),
    Spec::new("mount-proc", None, Optional),
    Spec::new("mount-binfmt", None, Optional),
    Spec::new("map-user", None, Required),
    Spec::new("map-users", None, Required),
    Spec::new("map-group", None, Required),
    Spec::new("map-groups", None, Required),
    Spec::new("map-root-user", Some('r'), Flag),
    Spec::new("map-current-user", Some('c'), Flag),
    Spec::new("map-auto", None, Flag),
    Spec::new("map-subids", None, Flag),
    Spec::new("propagation", None, Required),
    Spec::new("setgroups", None, Required),
    Spec::new("keep-caps", None, Flag),
    Spec::new("setuid", Some('S'), Required),
    Spec::new("setgid", Some('G'), Required),
    Spec::new("root", Some('R'), Required),
    Spec::new("wd", Some('w'), Required),
    Spec::new("monotonic", None, Required),
    Spec::new("boottime", None, Required),
    Spec::new("load-interp", Some('l'), Required),
];

const HELP: &str = "
Usage:
 unshare [options] [PROGRAM [ARGUMENT]...]

Run a program, or a shell, in new namespaces.

Namespaces, each kept after the program ends by a mount on FILE if one is given:
 -m, --mount[=FILE]       mounts
 -u, --uts[=FILE]         host name and domain name
 -i, --ipc[=FILE]         System V IPC and POSIX message queues
 -n, --net[=FILE]         network
 -p, --pid[=FILE]         process IDs, for the children only; see --fork
 -U, --user[=FILE]        user IDs, group IDs, and capabilities
 -C, --cgroup[=FILE]      cgroup root
 -T, --time[=FILE]        boot and monotonic clocks

Options:
 -r, --map-root-user      be root in the user namespace
 -c, --map-current-user   keep the same IDs in the user namespace
     --map-user USER      be USER in the user namespace
     --map-group GROUP    be GROUP in the user namespace
     --map-users IDS      map a range: INNER:OUTER:COUNT, auto, subids, or all
     --map-groups IDS     map a range of groups
     --map-auto           map the caller's subordinate IDs, from 0 on
     --map-subids         map the caller's subordinate IDs, as they are
     --setgroups allow|deny
                          let setgroups(2) work in the user namespace or not
     --keep-caps          keep the capabilities of the user namespace

 -f, --fork               run the program as a child
     --kill-child[=SIGNAL]
                          send the child SIGNAL (KILL) when unshare ends
     --propagation private|shared|slave|unchanged
                          mount propagation in the mount namespace (private)
     --mount-proc[=DIR]   mount proc on DIR (/proc)
     --mount-binfmt[=DIR] mount binfmt_misc on DIR (/proc/sys/fs/binfmt_misc)
 -l, --load-interp RULE   register an interpreter in the namespace
     --monotonic SECONDS  offset of the monotonic clock
     --boottime SECONDS   offset of the boot clock

 -R, --root DIR           run the program with DIR as its root directory
 -w, --wd DIR             run the program in DIR
 -S, --setuid UID         run the program with this user ID
 -G, --setgid GID         run the program with this group ID and no others

 -h, --help               show this help and exit
 -V, --version            show the version and exit

See unshare(1).
";

/// Each namespace: its option, its unshare(2) flag, and its link under
/// /proc/PID/ns. New PID and time namespaces are for the children.
const NAMESPACES: [(&str, u32, &str); 8] = [
    ("user", NEWUSER, "user"),
    ("cgroup", NEWCGROUP, "cgroup"),
    ("ipc", NEWIPC, "ipc"),
    ("uts", NEWUTS, "uts"),
    ("net", NEWNET, "net"),
    ("pid", NEWPID, "pid_for_children"),
    ("mount", NEWNS, "mnt"),
    ("time", NEWTIME, "time_for_children"),
];

// mount(2). The values are those of the rust-lang libc crate.
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_NOEXEC: u64 = 8;
const MS_BIND: u64 = 4096;
const MS_REC: u64 = 16384;
const MS_PRIVATE: u64 = 1 << 18;
const MS_SLAVE: u64 = 1 << 19;
const MS_SHARED: u64 = 1 << 20;

const BINFMT: &str = "/proc/sys/fs/binfmt_misc";
const SIGKILL: i32 = 9;

/// What the command asks of the system.
pub trait Kernel: Accounts {
    fn pid(&mut self) -> i32;
    /// The effective user and group IDs.
    fn ids(&mut self) -> io::Result<(u32, u32)>;
    fn unshare(&mut self, flags: u32) -> io::Result<()>;
    fn fork(&mut self) -> io::Result<Fork>;
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus>;
    /// A new gate, which starts closed. Processes forked later share it.
    fn gate(&mut self) -> io::Result<usize>;
    /// Let one process through.
    fn open(&mut self, gate: usize);
    /// Wait until another process opens the gate. False means that no process
    /// is left to do so.
    fn pass(&mut self, gate: usize) -> bool;
    /// Hold these signals back, until `release`.
    fn hold(&mut self, signals: &[Signal]) -> io::Result<()>;
    fn release(&mut self) -> io::Result<()>;
    /// End as a child ended, or return the exit status to use.
    fn end_as(&mut self, status: ExitStatus) -> u8;
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()>;
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>>;
    /// Write an existing file in one write(2). The error says if it opened.
    fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), (bool, io::Error)>;
    fn mount(&mut self, source: &str, target: &OsStr, kind: &str, flags: u64) -> io::Result<()>;
    fn chroot(&mut self, path: &OsStr) -> io::Result<()>;
    fn chdir(&mut self, path: &OsStr) -> io::Result<()>;
    fn clear_groups(&mut self) -> io::Result<()>;
    fn setgid(&mut self, gid: u32) -> io::Result<()>;
    fn setuid(&mut self, uid: u32) -> io::Result<()>;
    /// Let the permitted capabilities outlast a change of user from root.
    fn retain_capabilities(&mut self) -> io::Result<()>;
    /// Make the permitted capabilities ambient. The error names the call.
    fn keep_capabilities(&mut self) -> Result<(), (&'static str, io::Error)>;
    /// Run a program and wait for it.
    fn run(&mut self, words: &[OsString]) -> io::Result<ExitStatus>;
    /// The caller's shell, from SHELL.
    fn shell(&mut self) -> Option<OsString>;
    /// Replace this process, searching PATH; return only on failure.
    fn exec(&mut self, words: &[&OsStr]) -> io::Error;
    /// Replace this process with a login shell; return only on failure.
    fn exec_shell(&mut self, path: &OsStr) -> io::Error;
}

#[derive(Default)]
struct System {
    gates: Vec<(io::PipeReader, Option<io::PipeWriter>)>,
    /// The signals that were held back before `hold`.
    old: SignalSet,
}
impl Accounts for System {
    fn user(&self, name: &OsStr) -> Option<User> {
        bu_privilege::System.user(name)
    }
    fn user_by_id(&self, uid: u32) -> Option<User> {
        bu_privilege::System.user_by_id(uid)
    }
    fn group(&self, name: &OsStr) -> Option<u32> {
        bu_privilege::System.group(name)
    }
    fn groups(&self, user: &User) -> io::Result<Vec<u32>> {
        bu_privilege::System.groups(user)
    }
}
impl Kernel for System {
    fn pid(&mut self) -> i32 {
        std::process::id() as i32
    }
    fn ids(&mut self) -> io::Result<(u32, u32)> {
        Ok((bu_sys::privilege::ids(false)?[1], bu_sys::privilege::ids(true)?[1]))
    }
    fn unshare(&mut self, flags: u32) -> io::Result<()> {
        // With no namespace to make, a sandbox can still refuse the call.
        if flags == 0 {
            return Ok(());
        }
        bu_sys::namespace::unshare(flags)
    }
    fn fork(&mut self) -> io::Result<Fork> {
        bu_sys::shell::fork()
    }
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus> {
        bu_privilege::wait(pid)
    }
    fn gate(&mut self) -> io::Result<usize> {
        let (reader, writer) = io::pipe()?;
        self.gates.push((reader, Some(writer)));
        Ok(self.gates.len() - 1)
    }
    fn open(&mut self, gate: usize) {
        if let Some(writer) = &mut self.gates[gate].1 {
            // If nobody waits, the wait for that process tells why.
            let _ = writer.write_all(b"\n");
        }
    }
    fn pass(&mut self, gate: usize) -> bool {
        let (reader, writer) = &mut self.gates[gate];
        *writer = None;
        io::Read::read_exact(reader, &mut [0]).is_ok()
    }
    fn hold(&mut self, signals: &[Signal]) -> io::Result<()> {
        let mut set = SignalSet::default();
        signals.iter().for_each(|signal| set.insert(*signal));
        self.old = set.block()?;
        Ok(())
    }
    fn release(&mut self) -> io::Result<()> {
        self.old.restore()
    }
    fn end_as(&mut self, status: ExitStatus) -> u8 {
        bu_privilege::end_as(status)
    }
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()> {
        bu_sys::privilege::set_death_signal(signal)
    }
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), (bool, io::Error)> {
        let mut file = std::fs::File::options().write(true).open(path).map_err(|e| (false, e))?;
        file.write_all(bytes).map_err(|e| (true, e))
    }
    fn mount(&mut self, source: &str, target: &OsStr, kind: &str, flags: u64) -> io::Result<()> {
        bu_sys::disk::attach(OsStr::new(source), target, OsStr::new(kind), flags, OsStr::new(""))
    }
    fn chroot(&mut self, path: &OsStr) -> io::Result<()> {
        bu_sys::process::chroot(&std::ffi::CString::new(path.as_bytes())?)
    }
    fn chdir(&mut self, path: &OsStr) -> io::Result<()> {
        std::env::set_current_dir(path)
    }
    fn clear_groups(&mut self) -> io::Result<()> {
        bu_sys::process::setgroups(&[])
    }
    fn setgid(&mut self, gid: u32) -> io::Result<()> {
        bu_sys::process::setgid(gid)
    }
    fn setuid(&mut self, uid: u32) -> io::Result<()> {
        bu_sys::process::setuid(uid)
    }
    fn retain_capabilities(&mut self) -> io::Result<()> {
        bu_sys::privilege::keep_capabilities(true)
    }
    fn keep_capabilities(&mut self) -> Result<(), (&'static str, io::Error)> {
        bu_privilege::keep_capabilities()
    }
    fn run(&mut self, words: &[OsString]) -> io::Result<ExitStatus> {
        std::process::Command::new(&words[0]).args(&words[1..]).status()
    }
    fn shell(&mut self) -> Option<OsString> {
        std::env::var_os("SHELL")
    }
    fn exec(&mut self, words: &[&OsStr]) -> io::Error {
        bu_sys::shell::Environment::current().exec(words)
    }
    fn exec_shell(&mut self, path: &OsStr) -> io::Error {
        bu_privilege::exec_shell(path, &bu_sys::shell::Environment::current())
    }
}

/// Why the command stops: a message, unless another process has given it, and
/// the exit status.
#[derive(Debug, PartialEq, Eq)]
struct Stop(Option<String>, u8);

impl From<String> for Stop {
    fn from(message: String) -> Self {
        Self(Some(message), 1)
    }
}

fn failure(action: impl std::fmt::Display, error: &io::Error) -> Stop {
    format!("{action}: {}", bu_diag::file_error(error)).into()
}

fn own_ids(kernel: &mut dyn Kernel) -> Result<(u32, u32), Stop> {
    kernel.ids().map_err(|e| failure("cannot read the user and group IDs", &e))
}

fn write(path: &str, bytes: &[u8], kernel: &mut dyn Kernel) -> Result<(), Stop> {
    kernel.write(path, bytes).map_err(|(opened, e)| {
        failure(if opened { format!("write failed {path}") } else { format!("cannot open {path}") }, &e)
    })
}

/// The map of one kind of ID.
#[derive(Default)]
struct Ids {
    /// The caller's own ID in the namespace.
    single: Option<u32>,
    requests: Vec<Request>,
    /// The ranges the requests stand for.
    ranges: Vec<Range>,
}

/// What the options ask for.
#[derive(Default)]
struct Plan<'a> {
    flags: u32,
    /// The places in NAMESPACES of the namespaces to keep, and their files.
    files: Vec<(usize, &'a OsStr)>,
    fork: bool,
    kill: Option<i32>,
    proc: Option<&'a OsStr>,
    binfmt: Option<&'a OsStr>,
    /// The interpreter to register. Nothing is registered for an empty one.
    rule: Option<&'a OsStr>,
    users: Ids,
    groups: Ids,
    setgroups: Option<bool>,
    propagation: Option<u64>,
    keep: bool,
    uid: Option<u32>,
    gid: Option<u32>,
    root: Option<&'a OsStr>,
    directory: Option<&'a OsStr>,
    monotonic: Option<i64>,
    boottime: Option<i64>,
}

impl<'a> Plan<'a> {
    fn new(options: &[OptionValue<'a>], kernel: &mut dyn Kernel) -> Result<Self, Stop> {
        let mut plan = Plan { propagation: Some(MS_REC | MS_PRIVATE), ..Plan::default() };
        for option in options {
            plan.option(option.name, option.value, kernel)?;
        }
        if plan.monotonic.or(plan.boottime).is_some() && plan.flags & NEWTIME == 0 {
            let text = "options --monotonic and --boottime require unsharing of a time namespace (-T)";
            return Err(text.to_string().into());
        }
        if plan.setgroups == Some(true) && plan.denies_groups() {
            let text = "options --setgroups=allow and --map-group are mutually exclusive";
            return Err(text.to_string().into());
        }
        Ok(plan)
    }

    fn option(&mut self, name: &str, value: Option<&'a OsStr>, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        let text = value.unwrap_or_default();
        if let Some(index) = NAMESPACES.iter().position(|(option, ..)| *option == name) {
            self.flags |= NAMESPACES[index].1;
            self.files.retain(|(kept, _)| value.is_none() || *kept != index);
            self.files.extend(value.map(|file| (index, file)));
            return Ok(());
        }
        let seconds = |what: &str| {
            decimal(text, i64::MIN, i64::MAX).map_err(|bad| message(&format!("failed to parse {what} offset"), text, bad))
        };
        let id = |what: &str| bu_privilege::id(text).map_err(|bad| message(&format!("failed to parse {what}"), text, bad));
        if name.starts_with("map-") {
            self.flags |= NEWUSER;
        }
        match name {
            "fork" => self.fork = true,
            "kill-child" => {
                self.fork = true;
                self.kill = Some(match value {
                    None => SIGKILL,
                    Some(name) => bu_privilege::signal_number(name)
                        .ok_or_else(|| format!("unknown signal: {}", name.to_string_lossy()))?,
                });
            }
            "mount-proc" => {
                self.flags |= NEWNS;
                self.proc = Some(value.unwrap_or(OsStr::new("/proc")));
            }
            "mount-binfmt" | "load-interp" => {
                self.flags |= NEWNS | NEWUSER;
                if name == "load-interp" {
                    self.rule = Some(text);
                }
                let place = if name == "mount-binfmt" { value } else { self.binfmt };
                self.binfmt = Some(place.unwrap_or(OsStr::new(BINFMT)));
                // The usual place is in proc, whose own mount has to be new.
                if place.is_none() || name == "load-interp" {
                    self.proc = self.proc.or(Some(OsStr::new("/proc")));
                }
            }
            "map-user" => {
                let uid = bu_privilege::uid(kernel, text);
                self.users.single = Some(uid.map_err(|bad| message("failed to parse uid", text, bad))?);
            }
            "map-group" => {
                let gid = bu_privilege::gid(kernel, text);
                self.groups.single = Some(gid.map_err(|bad| message("failed to parse gid", text, bad))?);
            }
            "map-root-user" => (self.users.single, self.groups.single) = (Some(0), Some(0)),
            "map-current-user" => {
                let (uid, gid) = own_ids(kernel)?;
                (self.users.single, self.groups.single) = (Some(uid), Some(gid));
            }
            "map-users" | "map-groups" => {
                let request = Request::parse(text).ok_or_else(|| format!("invalid mapping '{}'", text.to_string_lossy()))?;
                let ids = if name == "map-users" { &mut self.users } else { &mut self.groups };
                ids.requests.push(request);
            }
            "map-auto" | "map-subids" => {
                let request = if name == "map-auto" { Request::Auto } else { Request::Subordinate };
                self.users.requests.push(request);
                self.groups.requests.push(request);
            }
            "propagation" => {
                self.propagation = match text.as_bytes() {
                    b"private" => Some(MS_REC | MS_PRIVATE),
                    b"shared" => Some(MS_REC | MS_SHARED),
                    b"slave" => Some(MS_REC | MS_SLAVE),
                    b"unchanged" => None,
                    _ => return Err(format!("unsupported propagation mode: {}", text.to_string_lossy()).into()),
                }
            }
            "setgroups" => {
                self.setgroups = Some(match text.as_bytes() {
                    b"allow" => true,
                    b"deny" => false,
                    _ => return Err(format!("unsupported --setgroups argument '{}'", text.to_string_lossy()).into()),
                })
            }
            "keep-caps" => self.keep = true,
            "setuid" => self.uid = Some(id("uid")?),
            "setgid" => self.gid = Some(id("gid")?),
            "root" => self.root = Some(text),
            "wd" => self.directory = Some(text),
            "monotonic" => self.monotonic = Some(seconds("monotonic")?),
            _ => self.boottime = Some(seconds("boottime")?),
        }
        Ok(())
    }

    /// A process may map its own group only once it gives up setgroups(2).
    fn denies_groups(&self) -> bool {
        self.groups.single.is_some() && self.groups.requests.is_empty()
    }

    /// Find the ranges that `auto`, `subids`, and `all` stand for.
    fn resolve(&mut self, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        if self.users.requests.is_empty() && self.groups.requests.is_empty() {
            return Ok(());
        }
        let caller = own_ids(kernel)?.0;
        for (ids, file, map) in [
            (&mut self.users, "/etc/subuid", "/proc/self/uid_map"),
            (&mut self.groups, "/etc/subgid", "/proc/self/gid_map"),
        ] {
            for request in &ids.requests {
                let mut read = |path: &str| {
                    kernel.read(path).map_err(|e| failure(format!("could not open '{path}'"), &e))
                };
                match request {
                    Request::Range(range) => ids.ranges.push(*range),
                    Request::All => ids.ranges.extend(map::all(&String::from_utf8_lossy(&read(map)?))),
                    Request::Auto | Request::Subordinate => {
                        let text = read(file)?;
                        let user = kernel.user_by_id(caller);
                        let user = user.unwrap_or_else(|| User { name: caller.to_string().into(), uid: caller, ..User::default() });
                        let range = map::subordinate(&text, &user).ok_or_else(|| {
                            format!("no line matching user \"{}\" in {file}", user.name.to_string_lossy())
                        })?;
                        let inner = if *request == Request::Auto { 0 } else { range.outer };
                        ids.ranges.push(Range { inner, ..range });
                    }
                }
            }
        }
        Ok(())
    }

    /// What has to be done from outside the new namespaces.
    fn helps(&self) -> bool {
        !self.files.is_empty() || !self.users.requests.is_empty() || !self.groups.requests.is_empty()
    }

    /// Whether a file is to keep the PID namespace. That works only once the
    /// namespace has had its first process.
    fn late(&self) -> bool {
        self.fork && self.files.iter().any(|(index, _)| NAMESPACES[*index].1 == NEWPID)
    }

    fn keep_files(&self, late: bool, target: i32, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        for (index, file) in &self.files {
            let (_, flag, link) = NAMESPACES[*index];
            if (self.fork && flag == NEWPID) == late {
                let source = format!("/proc/{target}/ns/{link}");
                kernel
                    .mount(&source, file, "", MS_BIND)
                    .map_err(|e| failure(format!("mount {source} on {} failed", file.to_string_lossy()), &e))?;
            }
        }
        Ok(())
    }

    /// Map the ranges of a process's new user namespace. Root writes the maps.
    /// Anyone else needs newuidmap(1) and newgidmap(1), which know what the
    /// caller may map.
    fn map_ranges(&self, target: i32, (uid, gid): (u32, u32), kernel: &mut dyn Kernel) -> Result<(), Stop> {
        for (ids, own, map, program) in
            [(&self.users, uid, "uid_map", "newuidmap"), (&self.groups, gid, "gid_map", "newgidmap")]
        {
            let lines = map::combine(ids.single.map(|id| (id, own)), &ids.ranges);
            if ids.requests.is_empty() || lines.is_empty() {
                continue;
            }
            if uid == 0 {
                let line = |range: &Range| format!("{} {} {}\n", range.inner, range.outer, range.count);
                let (path, text) = (format!("/proc/{target}/{map}"), lines.iter().map(line).collect::<String>());
                kernel.write(&path, text.as_bytes()).map_err(|(opened, e)| {
                    failure(format!("failed to {} {path}", if opened { "write" } else { "open" }), &e)
                })?;
                continue;
            }
            let numbers = lines.iter().flat_map(|range| [range.inner, range.outer, range.count]);
            let mut words = vec![OsString::from(program), target.to_string().into()];
            words.extend(numbers.map(|number| number.to_string().into()));
            let status = kernel.run(&words).map_err(|e| {
                let (message, status) = bu_privilege::not_run(&words[0], &e);
                Stop(Some(message), status)
            })?;
            if !status.success() {
                return Err(Stop(None, status.code().unwrap_or(1) as u8));
            }
        }
        Ok(())
    }

    /// The helper process: wait for the namespaces to be there, and make what
    /// only an outsider can.
    fn help(&self, target: i32, own: (u32, u32), [go, done]: [usize; 2], kernel: &mut dyn Kernel) -> Result<u8, Stop> {
        for late in [false, true] {
            if late && !self.late() {
                break;
            }
            // If the other process ends first, it has said why.
            if !kernel.pass(go) {
                return Ok(1);
            }
            if !late {
                self.map_ranges(target, own, kernel)?;
            }
            self.keep_files(late, target, kernel)?;
            kernel.open(done);
        }
        Ok(0)
    }

    /// The caller's own IDs and the setting for setgroups(2).
    fn map_self(&self, (uid, gid): (u32, u32), kernel: &mut dyn Kernel) -> Result<(), Stop> {
        if let (Some(id), true) = (self.users.single, self.users.requests.is_empty()) {
            write("/proc/self/uid_map", format!("{id} {uid} 1").as_bytes(), kernel)?;
        }
        if let (Some(id), true) = (self.groups.single, self.groups.requests.is_empty()) {
            write("/proc/self/gid_map", format!("{id} {gid} 1").as_bytes(), kernel)?;
        }
        Ok(())
    }

    /// Make the namespaces, and run the program in them.
    fn execute(&self, words: &[&OsStr], kernel: &mut dyn Kernel) -> Result<u8, Stop> {
        // Only a user namespace maps them.
        let own = if self.flags & NEWUSER != 0 { own_ids(kernel)? } else { (0, 0) };
        let gate = |kernel: &mut dyn Kernel| kernel.gate().map_err(|e| failure("pipe failed", &e));
        let fork = |kernel: &mut dyn Kernel| kernel.fork().map_err(|e| failure("fork failed", &e));
        let mut helper = None;
        if self.helps() {
            let gates = [gate(kernel)?, gate(kernel)?];
            let target = kernel.pid();
            match fork(kernel)? {
                Fork::Child => return self.help(target, own, gates, kernel),
                Fork::Parent(pid) => helper = Some((pid, gates)),
            }
        }
        // Let the helper take its next step, and stop if it could not.
        let next = |kernel: &mut dyn Kernel| match helper {
            Some((pid, [go, done])) => {
                kernel.open(go);
                if kernel.pass(done) {
                    return Ok(());
                }
                let status = kernel.wait(pid).map_err(|e| failure("waitpid failed", &e))?;
                Err(Stop(None, status.code().unwrap_or(1) as u8))
            }
            None => Ok(()),
        };
        kernel.unshare(self.flags).map_err(|e| failure("unshare failed", &e))?;
        // The kernel takes this only before the map of the groups.
        if let Some(allow) = self.setgroups.or(self.denies_groups().then_some(false)) {
            const PATH: &str = "/proc/self/setgroups";
            let text: &[u8] = if allow { b"allow" } else { b"deny" };
            write(PATH, text, kernel)?;
        }
        next(kernel)?;
        self.map_self(own, kernel)?;
        // time_namespaces(7) gives the clocks these names.
        for (clock, offset) in [("monotonic", self.monotonic), ("boottime", self.boottime)] {
            const PATH: &str = "/proc/self/timens_offsets";
            let Some(seconds) = offset else { continue };
            kernel.write(PATH, format!("{clock} {seconds} 0").as_bytes()).map_err(|(opened, e)| {
                failure(format!("failed to {} {PATH}", if opened { "write to" } else { "open" }), &e)
            })?;
        }
        if self.fork {
            // The child waits until nothing here can fail.
            let start = gate(kernel)?;
            // With --kill-child, a SIGTERM to this process ends both.
            let held: &[Signal] = if self.kill.is_none() { &[Signal::INT, Signal::TERM] } else { &[Signal::INT] };
            kernel.hold(held).map_err(|e| failure("sigprocmask block failed", &e))?;
            let pid = match fork(kernel)? {
                Fork::Child => {
                    kernel.release().map_err(|e| failure("sigprocmask restore failed", &e))?;
                    self.die_with_parent(kernel)?;
                    // A parent that is gone already sends no signal.
                    return if kernel.pass(start) { self.finish(words, kernel) } else { Ok(1) };
                }
                Fork::Parent(pid) => pid,
            };
            if self.late() {
                next(kernel)?;
            }
            kernel.open(start);
            let status = kernel.wait(pid).map_err(|e| failure("waitpid failed", &e))?;
            return Ok(kernel.end_as(status));
        }
        self.finish(words, kernel)
    }

    fn die_with_parent(&self, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        self.kill.map_or(Ok(()), |signal| kernel.set_death_signal(signal).map_err(|e| failure("prctl failed", &e)))
    }

    fn mount_binfmt(&self, place: &OsStr, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        let failed = |e: io::Error| failure(format!("mount {} failed", place.to_string_lossy()), &e);
        kernel.mount("binfmt_misc", place, "binfmt_misc", MS_NOSUID | MS_NODEV | MS_NOEXEC).map_err(failed)?;
        Ok(())
    }

    fn register(&self, place: &OsStr, kernel: &mut dyn Kernel) -> Result<(), Stop> {
        match self.rule {
            Some(rule) if !rule.is_empty() => write(&format!("{}/register", place.to_string_lossy()), rule.as_bytes(), kernel),
            _ => Ok(()),
        }
    }

    /// The last steps, in the process that becomes the program.
    fn finish(&self, words: &[&OsStr], kernel: &mut dyn Kernel) -> Result<u8, Stop> {
        let root = OsStr::new("/");
        if let (Some(mode), true) = (self.propagation, self.flags & NEWNS != 0) {
            kernel
                .mount("none", root, "", mode)
                .map_err(|e| failure("cannot change root filesystem propagation", &e))?;
        }
        // An interpreter that the kernel opens now comes from outside the new
        // root, so it is registered on this side too.
        let outside = self.root.is_some() && self.rule.is_some();
        if let (Some(place), true) = (self.binfmt, outside) {
            self.mount_binfmt(place, kernel)?;
            self.register(place, kernel)?;
        }
        if let Some(root) = self.root {
            let action = format!("cannot change root directory to '{}'", root.to_string_lossy());
            kernel.chroot(root).map_err(|e| failure(action, &e))?;
        }
        // A relative --wd starts at the directory unshare was run in, as the
        // reference has it, even when that is outside the new root.
        if let Some(path) = self.directory.or(self.root.map(|_| root)) {
            kernel.chdir(path).map_err(|e| failure(format!("cannot chdir to '{}'", path.to_string_lossy()), &e))?;
        }
        if let Some(place) = self.proc {
            let failed = |e: io::Error| failure(format!("mount {} failed", place.to_string_lossy()), &e);
            // Without this, a shared mount would carry the new one outside.
            if self.propagation != Some(MS_REC | MS_PRIVATE) {
                kernel.mount("none", place, "", MS_REC | MS_PRIVATE).map_err(failed)?;
            }
            kernel.mount("proc", place, "proc", MS_NOSUID | MS_NODEV | MS_NOEXEC).map_err(failed)?;
        }
        if let Some(place) = self.binfmt {
            self.mount_binfmt(place, kernel)?;
            if !outside {
                self.register(place, kernel)?;
            }
        }
        if let Some(gid) = self.gid {
            kernel.clear_groups().map_err(|e| failure("setgroups failed", &e))?;
            kernel.setgid(gid).map_err(|e| failure("setgid() failed", &e))?;
        }
        let keep = self.keep && self.flags & NEWUSER != 0;
        if let Some(uid) = self.uid {
            // Leaving root would empty the permitted set: capabilities(7).
            if keep && uid != 0 {
                kernel.retain_capabilities().map_err(|e| failure("prctl(PR_SET_KEEPCAPS) failed", &e))?;
            }
            kernel.setuid(uid).map_err(|e| failure("setuid() failed", &e))?;
        }
        if keep {
            kernel.keep_capabilities().map_err(|(call, e)| failure(call, &e))?;
        }
        if self.uid.is_some() || self.gid.is_some() {
            // A change of ID clears the signal: prctl(2).
            self.die_with_parent(kernel)?;
        }
        let shell = kernel.shell().unwrap_or_else(|| "/bin/sh".into());
        let (program, error) = match words {
            [] => (&*shell, kernel.exec_shell(&shell)),
            words => (words[0], kernel.exec(words)),
        };
        let (message, status) = bu_privilege::not_run(program, &error);
        Err(Stop(Some(message), status))
    }
}

/// Run unshare with `args`, its arguments after its name.
pub fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    // The program's own options follow it, so parsing stops at an operand.
    let parsed = match bu_opt::parse_native(TABLE, args, true, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => {
            let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
            return 1;
        }
    };
    for option in &parsed.options {
        match option.name {
            "help" => return u8::from(out.write_all(HELP.as_bytes()).is_err()),
            "version" => {
                let line = bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"));
                return u8::from(writeln!(out, "{line}").is_err());
            }
            _ => {}
        }
    }
    let result = Plan::new(&parsed.options, kernel).and_then(|mut plan| {
        plan.resolve(kernel)?;
        plan.execute(&parsed.operands, kernel)
    });
    match result {
        Ok(status) => status,
        Err(Stop(message, status)) => {
            if let Some(message) = message {
                let _ = writeln!(err, "{NAME}: {message}");
            }
            status
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System::default(), &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
