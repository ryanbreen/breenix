//! nsenter(1): run a program in the namespaces of another process.
//!
//! The options, their effects, and the messages follow util-linux 2.41.5's
//! nsenter(1) manual and its behavior as a black box. The kernel interfaces
//! are setns(2), namespaces(7), pidfd_open(2), pidfd_getfd(2), and ioctl_ns(2).
#![forbid(unsafe_code)]
use bu_intarg::{decimal, message};
use bu_opt::{Arg::*, OptionValue, Spec};
use bu_sys::{namespace::*, shell::Fork};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    process::{ExitCode, ExitStatus},
};

const NAME: &str = "nsenter";

const TABLE: &[Spec] = &[
    Spec::new("all", Some('a'), Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
    Spec::new("target", Some('t'), Required),
    Spec::new("mount", Some('m'), Optional),
    Spec::new("uts", Some('u'), Optional),
    Spec::new("ipc", Some('i'), Optional),
    Spec::new("net", Some('n'), Optional),
    Spec::new("net-socket", Some('N'), Required),
    Spec::new("pid", Some('p'), Optional),
    Spec::new("user", Some('U'), Optional),
    Spec::new("cgroup", Some('C'), Optional),
    Spec::new("time", Some('T'), Optional),
    Spec::new("setuid", Some('S'), Required),
    Spec::new("setgid", Some('G'), Required),
    Spec::new("root", Some('r'), Optional),
    Spec::new("wd", Some('w'), Optional),
    Spec::new("wdns", Some('W'), Optional),
    Spec::new("env", Some('e'), Flag),
    Spec::new("no-fork", Some('F'), Flag),
    Spec::new("join-cgroup", Some('c'), Flag),
    Spec::new("preserve-credentials", None, Flag),
    Spec::new("keep-caps", None, Flag),
    Spec::new("user-parent", None, Flag),
    Spec::new("follow-context", Some('Z'), Flag),
];

const HELP: &str = "
Usage:
 nsenter [options] [PROGRAM [ARGUMENT]...]

Run a program, or a shell, in the namespaces of another process.

Namespaces, each of the target process unless a FILE names one:
 -a, --all                  every namespace of the target
 -m, --mount[=FILE]         mounts
 -u, --uts[=FILE]           host name and domain name
 -i, --ipc[=FILE]           System V IPC and POSIX message queues
 -n, --net[=FILE]           network
 -N, --net-socket FD        the network of the target's socket FD
 -p, --pid[=FILE]           process IDs
 -U, --user[=FILE]          user IDs, group IDs, and capabilities
     --user-parent          the parent of the user namespace
 -C, --cgroup[=FILE]        cgroup root
 -T, --time[=FILE]          boot and monotonic clocks

Options:
 -t, --target PID           the target process
 -S, --setuid UID|follow    run with this user ID, or the target's
 -G, --setgid GID|follow    run with this group ID, or the target's
     --preserve-credentials keep the IDs in a user namespace
     --keep-caps            keep the capabilities of the user namespace
 -r, --root[=DIR]           set the root directory, by default the target's
 -w, --wd[=DIR]             set the working directory, by default the target's
 -W, --wdns=DIR             set the working directory inside the namespaces
 -e, --env                  use the environment of the target
 -F, --no-fork              do not fork for a PID namespace
 -c, --join-cgroup          join the cgroup of the target
 -Z, --follow-context       use the SELinux context of the target

 -h, --help                 show this help and exit
 -V, --version              show the version and exit

See nsenter(1).
";

/// Each namespace: its option, its setns(2) flag, and its link under
/// /proc/PID.
const NAMESPACES: [(&str, u32, &str); 8] = [
    ("user", NEWUSER, "ns/user"),
    ("cgroup", NEWCGROUP, "ns/cgroup"),
    ("ipc", NEWIPC, "ns/ipc"),
    ("uts", NEWUTS, "ns/uts"),
    ("net", NEWNET, "ns/net"),
    ("pid", NEWPID, "ns/pid"),
    ("mount", NEWNS, "ns/mnt"),
    ("time", NEWTIME, "ns/time"),
];
const USER: usize = 0;
const NET: usize = 4;
const PID: usize = 5;

/// An open file, by the order in which it was opened.
type Handle = usize;

/// What the command asks of the system.
pub trait Kernel {
    fn open(&mut self, path: &OsStr) -> io::Result<Handle>;
    fn open_to_write(&mut self, path: &str) -> io::Result<Handle>;
    fn write(&mut self, file: Handle, bytes: &[u8]) -> io::Result<()>;
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>>;
    /// Whether there is such a file. An error means that this is not known.
    fn exists(&mut self, path: &str) -> io::Result<bool>;
    /// Whether two paths lead to one file.
    fn same(&mut self, one: &str, other: &str) -> io::Result<bool>;
    /// The owner and group of a file.
    fn owner(&mut self, path: &str) -> io::Result<(u32, u32)>;
    /// Whether the unified cgroup tree is mounted at its usual place.
    fn cgroup2(&mut self) -> bool;
    fn open_process(&mut self, pid: i32) -> io::Result<Handle>;
    fn take_descriptor(&mut self, process: Handle, fd: i32) -> io::Result<Handle>;
    /// The network namespace of a socket.
    fn socket_network(&mut self, socket: Handle) -> io::Result<Handle>;
    /// The user namespace that owns a namespace.
    fn owning(&mut self, namespace: Handle) -> io::Result<Handle>;
    fn setns(&mut self, file: Handle, flags: u32) -> io::Result<()>;
    /// Go to an open directory.
    fn go(&mut self, directory: Handle) -> io::Result<()>;
    /// Go to the root directory.
    fn go_to_root(&mut self) -> io::Result<()>;
    /// Make the current directory the root directory.
    fn chroot_here(&mut self) -> io::Result<()>;
    fn clear_groups(&mut self) -> io::Result<()>;
    fn setgid(&mut self, gid: u32) -> io::Result<()>;
    fn setuid(&mut self, uid: u32) -> io::Result<()>;
    /// Let the permitted capabilities outlast a change of user from root.
    fn retain_capabilities(&mut self) -> io::Result<()>;
    /// Make the permitted capabilities ambient. The error names the call.
    fn keep_capabilities(&mut self) -> Result<(), (&'static str, io::Error)>;
    fn selinux(&mut self) -> io::Result<bool>;
    /// The SELinux context the next program runs in.
    fn set_label(&mut self, label: &[u8]) -> io::Result<()>;
    fn fork(&mut self) -> io::Result<Fork>;
    /// Wait for a child to end, and stop and go on as it does.
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus>;
    /// End as a child ended, or return the exit status to use.
    fn end_as(&mut self, status: ExitStatus) -> u8;
    /// Replace this process, with its environment or another one: with the
    /// program that `words` names, or with the shell of that environment.
    /// This returns only on failure, with the name of the program.
    fn exec(&mut self, words: &[&OsStr], environment: Option<&[(OsString, OsString)]>) -> (OsString, io::Error);
}

#[derive(Default)]
struct System {
    files: Vec<OwnedFd>,
}
impl System {
    fn keep(&mut self, file: impl Into<OwnedFd>) -> Handle {
        self.files.push(file.into());
        self.files.len() - 1
    }
}
impl Kernel for System {
    fn open(&mut self, path: &OsStr) -> io::Result<Handle> {
        File::open(path).map(|file| self.keep(file))
    }
    fn open_to_write(&mut self, path: &str) -> io::Result<Handle> {
        File::options().write(true).open(path).map(|file| self.keep(file))
    }
    fn write(&mut self, file: Handle, bytes: &[u8]) -> io::Result<()> {
        File::from(self.files[file].try_clone()?).write_all(bytes)
    }
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn exists(&mut self, path: &str) -> io::Result<bool> {
        std::path::Path::new(path).try_exists()
    }
    fn same(&mut self, one: &str, other: &str) -> io::Result<bool> {
        let id = |path: &str| std::fs::metadata(path).map(|data| (data.dev(), data.ino()));
        Ok(id(one)? == id(other)?)
    }
    fn owner(&mut self, path: &str) -> io::Result<(u32, u32)> {
        std::fs::metadata(path).map(|data| (data.uid(), data.gid()))
    }
    fn cgroup2(&mut self) -> bool {
        // cgroups(7): CGROUP2_SUPER_MAGIC.
        const MAGIC: u64 = 0x6367_7270;
        File::open(CGROUPS).and_then(|file| filesystem_type(file.as_fd())).is_ok_and(|kind| kind == MAGIC)
    }
    fn open_process(&mut self, pid: i32) -> io::Result<Handle> {
        bu_sys::namespace::open_process(pid).map(|file| self.keep(file))
    }
    fn take_descriptor(&mut self, process: Handle, fd: i32) -> io::Result<Handle> {
        bu_sys::namespace::take_descriptor(self.files[process].as_fd(), fd).map(|file| self.keep(file))
    }
    fn socket_network(&mut self, socket: Handle) -> io::Result<Handle> {
        bu_sys::namespace::socket_network(self.files[socket].as_fd()).map(|file| self.keep(file))
    }
    fn owning(&mut self, namespace: Handle) -> io::Result<Handle> {
        bu_sys::namespace::owner(&File::from(self.files[namespace].try_clone()?)).map(|file| self.keep(file))
    }
    fn setns(&mut self, file: Handle, flags: u32) -> io::Result<()> {
        bu_sys::namespace::setns(self.files[file].as_fd(), flags)
    }
    fn go(&mut self, directory: Handle) -> io::Result<()> {
        bu_sys::change_directory(self.files[directory].as_fd())
    }
    fn go_to_root(&mut self) -> io::Result<()> {
        std::env::set_current_dir("/")
    }
    fn chroot_here(&mut self) -> io::Result<()> {
        bu_sys::process::chroot(c".")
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
    fn selinux(&mut self) -> io::Result<bool> {
        bu_privilege::selinux()
    }
    fn set_label(&mut self, label: &[u8]) -> io::Result<()> {
        bu_privilege::set_label(label)
    }
    fn fork(&mut self) -> io::Result<Fork> {
        bu_sys::shell::fork()
    }
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus> {
        bu_privilege::follow(pid)
    }
    fn end_as(&mut self, status: ExitStatus) -> u8 {
        bu_privilege::end_as(status)
    }
    fn exec(&mut self, words: &[&OsStr], entries: Option<&[(OsString, OsString)]>) -> (OsString, io::Error) {
        use bu_sys::shell::Environment;
        let environment = entries.map_or_else(Environment::current, Environment::new);
        if let Some(program) = words.first() {
            return (program.into(), environment.exec(words));
        }
        let shell = match entries {
            Some(entries) => entries.iter().find(|(name, _)| name == "SHELL").map(|(_, value)| value.clone()),
            None => std::env::var_os("SHELL"),
        };
        let shell = shell.unwrap_or_else(|| "/bin/sh".into());
        let error = bu_privilege::exec_shell(&shell, &environment);
        (shell, error)
    }
}

const CGROUPS: &str = "/sys/fs/cgroup";

fn failure(action: impl std::fmt::Display, error: &io::Error) -> String {
    format!("{action}: {}", bu_diag::file_error(error))
}

/// A user or group ID to take on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Id {
    Follow,
    Number(u32),
}

/// A directory, by its path, or else the target's.
type Place<'a> = Option<Option<&'a OsStr>>;

/// What the options ask for.
#[derive(Default)]
struct Plan<'a> {
    target: Option<i32>,
    all: bool,
    /// For each of NAMESPACES, whether to enter it.
    enter: [bool; 8],
    /// The namespaces that files name.
    files: [Option<Handle>; 8],
    parent: bool,
    socket: Option<i32>,
    uid: Option<Id>,
    gid: Option<Id>,
    preserve: bool,
    keep: bool,
    root: Place<'a>,
    directory: Place<'a>,
    inner: Option<&'a OsStr>,
    environment: bool,
    no_fork: bool,
    cgroup: bool,
    context: bool,
}

/// What the plan has open before the namespaces change.
#[derive(Default)]
struct Opened {
    process: Option<Handle>,
    root: Option<Handle>,
    directory: Option<Handle>,
    cgroup: Option<Handle>,
    context: Option<Vec<u8>>,
    environment: Option<Vec<(OsString, OsString)>>,
    uid: Option<u32>,
    gid: Option<u32>,
}

fn open(path: impl AsRef<OsStr>, kernel: &mut dyn Kernel) -> Result<Handle, String> {
    let path = path.as_ref();
    kernel.open(path).map_err(|e| failure(format!("cannot open {}", path.to_string_lossy()), &e))
}

impl<'a> Plan<'a> {
    fn new(options: &[OptionValue<'a>], kernel: &mut dyn Kernel) -> Result<Self, String> {
        let mut plan = Plan::default();
        for option in options {
            let text = option.value.unwrap_or_default();
            if let Some(index) = NAMESPACES.iter().position(|(name, ..)| *name == option.name) {
                plan.enter[index] = true;
                if let Some(path) = option.value {
                    plan.files[index] = Some(open(path, kernel)?);
                }
                continue;
            }
            let id = |what: &str| match text.as_bytes() {
                b"follow" => Ok(Some(Id::Follow)),
                _ => bu_privilege::id(text)
                    .map(|id| Some(Id::Number(id)))
                    .map_err(|bad| message(&format!("failed to parse {what}"), text, bad)),
            };
            let number = |what: &str| {
                decimal(text, 0, i32::MAX.into())
                    .map(|number| number as i32)
                    .map_err(|bad| message(&format!("failed to parse {what}"), text, bad))
            };
            match option.name {
                "all" => plan.all = true,
                "target" => plan.target = Some(number("pid")?).filter(|&pid| pid != 0),
                "net-socket" => plan.socket = Some(number("file descriptor")?),
                "user-parent" => plan.parent = true,
                "setuid" => plan.uid = id("uid")?,
                "setgid" => plan.gid = id("gid")?,
                "preserve-credentials" => plan.preserve = true,
                "keep-caps" => plan.keep = true,
                "root" => plan.root = Some(option.value),
                "wd" => plan.directory = Some(option.value),
                // Without a directory this changes nothing, as in the
                // reference, but it still excludes --wd.
                "wdns" => plan.inner = Some(text),
                "env" => plan.environment = true,
                "no-fork" => plan.no_fork = true,
                "join-cgroup" => plan.cgroup = true,
                _ => plan.context = true,
            }
        }
        if plan.inner.is_some() && plan.directory.is_some() {
            return Err("mutually exclusive arguments: --wdns --wd".into());
        }
        Ok(plan)
    }

    /// The path of something of the target's.
    fn of_target(&self, what: &str, link: &str) -> Result<String, String> {
        let pid = self.target.ok_or_else(|| format!("neither filename nor target pid supplied for {what}"))?;
        Ok(format!("/proc/{pid}/{link}"))
    }

    /// Open a directory that an option names, or else the target's.
    fn open_place(&self, place: Place, link: &str, kernel: &mut dyn Kernel) -> Result<Option<Handle>, String> {
        place
            .map(|path| match path {
                Some(path) => open(path, kernel),
                None => open(self.of_target(link, link)?, kernel),
            })
            .transpose()
    }

    /// Enter every namespace that the kernel has: it has no file for a type that
    /// it lacks, and any other failure to find one is an error, as is a missing
    /// directory of them (no /proc). The user namespace counts only if it is
    /// another one: joining it again would bring back capabilities that the
    /// caller has dropped.
    fn enter_all(&mut self, kernel: &mut dyn Kernel) -> Result<(), String> {
        const OWN: &str = "/proc/self/ns";
        let listed = kernel.exists(OWN).and_then(|there| there.then_some(()).ok_or(io::ErrorKind::NotFound.into()));
        listed.map_err(|e| failure(format!("cannot open {OWN}"), &e))?;
        let theirs = format!("/proc/{}/ns/user", self.target.unwrap_or(0));
        for (index, (_, _, link)) in NAMESPACES.iter().enumerate() {
            let own = format!("/proc/self/{link}");
            if self.enter[index] || !kernel.exists(&own).map_err(|e| failure(format!("stat of {own} failed"), &e))? {
                continue;
            }
            self.enter[index] = index != USER
                || !kernel.same(&own, &theirs).map_err(|e| failure(format!("stat of {theirs} failed"), &e))?;
        }
        Ok(())
    }

    /// Open what the namespaces may hide later.
    fn prepare(&mut self, kernel: &mut dyn Kernel) -> Result<Opened, String> {
        const NO_TARGET: &str = "no target PID specified";
        if self.all {
            self.enter_all(kernel)?;
        }
        let wanted = |index: usize| self.enter[index] && self.files[index].is_none();
        let mut opened = Opened::default();
        if self.target.is_none() && (self.socket.is_some() || (0..8).any(wanted)) {
            return Err(NO_TARGET.into());
        }
        if let Some(pid) = self.target {
            // Through one descriptor, every namespace is that of one process,
            // even if its number is used again meanwhile.
            match kernel.open_process(pid) {
                Ok(process) => opened.process = Some(process),
                Err(e) if self.socket.is_some() => return Err(failure(format!("failed to pidfd_open() for {pid}"), &e)),
                // An older kernel has the files alone.
                Err(_) => {
                    for index in (0..8).filter(|&index| wanted(index)).collect::<Vec<_>>() {
                        self.files[index] = Some(open(format!("/proc/{pid}/{}", NAMESPACES[index].2), kernel)?);
                    }
                }
            }
        }
        if self.environment {
            let path = self.of_target("environ", "environ")?;
            let bytes = kernel.read(&path).map_err(|e| failure(format!("cannot open {path}"), &e))?;
            let entry = |entry: &[u8]| {
                let at = entry.iter().position(|&b| b == b'=')?;
                let part = |bytes: &[u8]| OsStr::from_bytes(bytes).to_owned();
                Some((part(&entry[..at]), part(&entry[at + 1..])))
            };
            opened.environment = Some(bytes.split(|&b| b == 0).filter_map(entry).collect());
        }
        opened.root = self.open_place(self.root, "root", kernel)?;
        opened.directory = self.open_place(self.directory, "cwd", kernel)?;
        for (id, group) in [(self.uid, false), (self.gid, true)] {
            let number = match id {
                Some(Id::Number(number)) => Some(number),
                Some(Id::Follow) => {
                    let path = self.of_target(if group { "setgid" } else { "setuid" }, "")?;
                    let (uid, gid) = kernel.owner(&path).map_err(|e| failure(format!("cannot open {path}"), &e))?;
                    Some(if group { gid } else { uid })
                }
                None => None,
            };
            *(if group { &mut opened.gid } else { &mut opened.uid }) = number;
        }
        if self.cgroup {
            let path = self.of_target("cgroup", "cgroup")?;
            if !kernel.cgroup2() {
                return Err("--join-cgroup is only supported in cgroup v2".into());
            }
            // cgroups(7): the unified tree has number 0 and no controllers.
            let text = kernel.read(&path).map_err(|e| failure(format!("cannot open {path}"), &e))?;
            let group = text.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(b"0::/"));
            let group = group.ok_or_else(|| format!("failed to find the cgroup of the target in {path}"))?;
            let path = format!("{CGROUPS}/{}/cgroup.procs", String::from_utf8_lossy(group));
            opened.cgroup = Some(kernel.open_to_write(&path).map_err(|e| failure(format!("cannot open {path}"), &e))?);
        }
        if self.context && kernel.selinux().map_err(|e| failure("cannot tell whether SELinux is running", &e))? {
            let path = format!("/proc/{}/attr/current", self.target.ok_or(NO_TARGET)?);
            let label = kernel.read(&path).map_err(|e| failure(format!("cannot open {path}"), &e))?;
            opened.context = Some(label);
        }
        if let (Some(fd), Some(process)) = (self.socket, opened.process) {
            let socket = kernel.take_descriptor(process, fd);
            let socket = socket.map_err(|e| failure(format!("cannot copy descriptor {fd} of the target"), &e))?;
            let network = kernel.socket_network(socket);
            let network = network.map_err(|e| failure(format!("cannot find the network of descriptor {fd}"), &e))?;
            (self.enter[NET], self.files[NET]) = (true, Some(network));
        }
        if self.parent {
            self.find_parent(kernel)?;
        }
        if !self.enter.contains(&true) {
            return Err("no namespace specified".into());
        }
        Ok(opened)
    }

    /// Enter the parent of the user namespace, or of the user namespace that owns
    /// the first other one.
    fn find_parent(&mut self, kernel: &mut dyn Kernel) -> Result<(), String> {
        let index = self.enter.iter().position(|&enter| enter).unwrap_or(USER);
        let below = match (self.files[index], self.target) {
            (Some(file), _) => file,
            (None, Some(pid)) => open(format!("/proc/{pid}/{}", NAMESPACES[index].2), kernel)?,
            (None, None) => return Err("no namespace specified".into()),
        };
        // The reference takes the owner of any other namespace first, and enters
        // the parent of that.
        let mut parent = kernel.owning(below);
        if let (Ok(owner), true) = (&parent, index != USER) {
            parent = kernel.owning(*owner);
        }
        let parent = parent.map_err(|e| failure("failed to open parent namespace", &e))?;
        (self.enter[USER], self.files[USER]) = (true, Some(parent));
        Ok(())
    }

    /// Enter the namespaces. A caller with enough rights enters the user
    /// namespace last, because it gives those rights up there. Any other
    /// caller gets the rights for the rest there, so what was refused before
    /// is tried again.
    fn enter(&self, process: Option<Handle>, kernel: &mut dyn Kernel) -> Result<(), String> {
        let mut steps: Vec<(Handle, u32, String)> = Vec::new();
        let direct = (0..8).filter(|&index| self.enter[index] && self.files[index].is_none());
        let flags = direct.fold(0, |flags, index| flags | NAMESPACES[index].1);
        if let (Some(process), true) = (process, flags & !NEWUSER != 0) {
            steps.push((process, flags & !NEWUSER, "namespaces".into()));
        }
        let file = |index: usize| {
            let (_, flag, link) = NAMESPACES[index];
            self.files[index].filter(|_| self.enter[index]).map(|file| (file, flag, format!("namespace '{link}'")))
        };
        steps.extend((1..8).filter_map(file));
        let failed = |what: &str, e: &io::Error| failure(format!("reassociate to {what} failed"), e);
        let user = self.enter[USER];
        let mut later = Vec::new();
        for (file, flags, what) in steps {
            match kernel.setns(file, flags) {
                Err(e) if user && e.kind() == io::ErrorKind::PermissionDenied => later.push((file, flags, what)),
                result => result.map_err(|e| failed(&what, &e))?,
            }
        }
        if let Some((file, flag, what)) = file(USER) {
            kernel.setns(file, flag).map_err(|e| failed(&what, &e))?;
        } else if let (Some(process), true) = (process, user) {
            // One call takes the target's own namespaces together.
            let together = later.iter().position(|(file, ..)| *file == process).map(|at| later.remove(at).1);
            kernel.setns(process, NEWUSER | together.unwrap_or(0)).map_err(|e| failed("namespaces", &e))?;
        }
        later.iter().try_for_each(|(file, flags, what)| kernel.setns(*file, *flags).map_err(|e| failed(what, &e)))
    }

    /// Set the root and working directories that the options name.
    fn place(&self, opened: &Opened, kernel: &mut dyn Kernel) -> Result<(), String> {
        const HERE: &str = "cannot open current working directory";
        let mut directory = opened.directory;
        if let Some(root) = opened.root {
            if directory.is_none() && self.inner.is_none() {
                directory = Some(kernel.open(OsStr::new(".")).map_err(|e| failure(HERE, &e))?);
            }
            kernel.go(root).map_err(|e| failure("change directory by root file descriptor failed", &e))?;
            kernel.chroot_here().map_err(|e| failure("chroot failed", &e))?;
            kernel.go_to_root().map_err(|e| failure("cannot change directory to /", &e))?;
        }
        if let Some(path) = self.inner.filter(|path| !path.is_empty()) {
            directory = Some(kernel.open(path).map_err(|e| failure(HERE, &e))?);
        }
        if let Some(directory) = directory {
            let action = "change directory by working directory file descriptor failed";
            kernel.go(directory).map_err(|e| failure(action, &e))?;
        }
        Ok(())
    }

    /// Enter the namespaces and run the program. An error comes with the exit
    /// status.
    fn execute(&mut self, words: &[&OsStr], kernel: &mut dyn Kernel) -> Result<u8, (String, u8)> {
        let error = |message: String| (message, 1);
        let opened = self.prepare(kernel).map_err(error)?;
        // A user namespace has its own IDs, and 0 is the one it surely has.
        let default = (self.enter[USER] && !self.preserve).then_some(0);
        let (uid, gid) = (opened.uid.or(default), opened.gid.or(default));
        // The namespace may forbid this, so do it on the outside too.
        let cleared = self.enter[USER] && gid.is_some() && kernel.clear_groups().is_ok();
        self.enter(opened.process, kernel).map_err(error)?;
        self.place(&opened, kernel).map_err(error)?;
        if let Some(cgroup) = opened.cgroup {
            // cgroups(7): 0 stands for the process that writes it.
            kernel.write(cgroup, b"0").map_err(|e| error(failure("cannot join the cgroup of the target", &e)))?;
        }
        if self.enter[PID] && !self.no_fork {
            if let Fork::Parent(pid) = kernel.fork().map_err(|e| error(failure("fork failed", &e)))? {
                let status = kernel.wait(pid).map_err(|e| error(failure("waitpid failed", &e)))?;
                return Ok(kernel.end_as(status));
            }
        }
        if let Some(gid) = gid {
            match kernel.clear_groups() {
                Err(e) if !cleared => return Err(error(failure("setgroups failed", &e))),
                _ => {}
            }
            kernel.setgid(gid).map_err(|e| error(failure("setgid() failed", &e)))?;
        }
        let keep = self.keep && self.enter[USER];
        if let Some(uid) = uid {
            // Leaving root would empty the permitted set: capabilities(7).
            if keep && uid != 0 {
                kernel.retain_capabilities().map_err(|e| error(failure("prctl(PR_SET_KEEPCAPS) failed", &e)))?;
            }
            kernel.setuid(uid).map_err(|e| error(failure("setuid() failed", &e)))?;
        }
        if keep {
            kernel.keep_capabilities().map_err(|(call, e)| error(failure(call, &e)))?;
        }
        if let Some(label) = &opened.context {
            kernel.set_label(label).map_err(|e| error(failure("cannot set the SELinux context", &e)))?;
        }
        let (program, e) = kernel.exec(words, opened.environment.as_deref());
        Err(bu_privilege::not_run(&program, &e))
    }
}

/// Run nsenter with `args`, its arguments after its name.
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
    let result = Plan::new(&parsed.options, kernel)
        .map_err(|message| (message, 1))
        .and_then(|mut plan| plan.execute(&parsed.operands, kernel));
    result.unwrap_or_else(|(message, status)| {
        let _ = writeln!(err, "{NAME}: {message}");
        status
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System::default(), &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
