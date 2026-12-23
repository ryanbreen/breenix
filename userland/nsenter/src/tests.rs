//! What a capture cannot show: the calls and their order, for a caller with
//! rights and one without; a kernel that refuses a call or lacks it; and the
//! help and version output. The texts and the order are those of util-linux
//! 2.41.5's nsenter, observed as a black box in the pinned image
//! (tools/bcapture/linux.Dockerfile).
use super::*;
use std::os::unix::process::ExitStatusExt;

#[derive(Default)]
struct Fake {
    log: Vec<String>,
    /// Calls that fail, with their error numbers. Each fails once.
    refuse: Vec<(&'static str, i32)>,
    files: usize,
    child: bool,
    status: i32,
    /// The target is in the user namespace of the caller.
    same: bool,
    selinux: bool,
    old_cgroups: bool,
    /// There is no /proc.
    unmounted: bool,
}

const EPERM: i32 = 1;
const EACCES: i32 = 13;

impl Fake {
    fn call(&mut self, name: &'static str, detail: impl std::fmt::Display) -> io::Result<()> {
        let call = format!("{name} {detail}").trim_end().to_string();
        self.log.push(call.clone());
        match self.refuse.iter().position(|(refused, _)| *refused == name || *refused == call) {
            Some(at) => Err(io::Error::from_raw_os_error(self.refuse.remove(at).1)),
            None => Ok(()),
        }
    }
    fn opens(&mut self, name: &'static str, detail: impl std::fmt::Display) -> io::Result<Handle> {
        self.call(name, format_args!("{detail} = {}", self.files + 1))?;
        self.files += 1;
        Ok(self.files)
    }
}
impl Kernel for Fake {
    fn open(&mut self, path: &OsStr) -> io::Result<Handle> {
        self.opens("open", path.to_string_lossy())
    }
    fn open_to_write(&mut self, path: &str) -> io::Result<Handle> {
        self.opens("open-to-write", path)
    }
    fn write(&mut self, file: Handle, bytes: &[u8]) -> io::Result<()> {
        self.call("write", format_args!("{file} {}", String::from_utf8_lossy(bytes)))
    }
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.call("read", path)?;
        Ok(match path.rsplit('/').next() {
            Some("environ") => b"A=1\0bad\0B==2\0".into(),
            Some("cgroup") => b"5:cpu:/old\n0::/a/b\n".into(),
            _ => b"label".into(),
        })
    }
    fn exists(&mut self, path: &str) -> io::Result<bool> {
        // Only a failure is worth a line in the log.
        if self.refuse.iter().any(|(refused, _)| refused.strip_prefix("exists ") == Some(path)) {
            self.call("exists", path)?;
        }
        Ok(!self.unmounted && !path.ends_with("time"))
    }
    fn same(&mut self, one: &str, other: &str) -> io::Result<bool> {
        assert_eq!(one, "/proc/self/ns/user");
        self.call("same", other).map(|()| self.same)
    }
    fn owner(&mut self, path: &str) -> io::Result<(u32, u32)> {
        self.call("owner", path).map(|()| (7, 8))
    }
    fn cgroup2(&mut self) -> bool {
        !self.old_cgroups
    }
    fn open_process(&mut self, pid: i32) -> io::Result<Handle> {
        self.opens("process", pid)
    }
    fn take_descriptor(&mut self, process: Handle, fd: i32) -> io::Result<Handle> {
        self.opens("take", format_args!("{process} {fd}"))
    }
    fn socket_network(&mut self, socket: Handle) -> io::Result<Handle> {
        self.opens("network", socket)
    }
    fn owning(&mut self, namespace: Handle) -> io::Result<Handle> {
        self.opens("owning", namespace)
    }
    fn setns(&mut self, file: Handle, flags: u32) -> io::Result<()> {
        self.call("setns", format_args!("{file} {flags:#x}"))
    }
    fn go(&mut self, directory: Handle) -> io::Result<()> {
        self.call("go", directory)
    }
    fn go_to_root(&mut self) -> io::Result<()> {
        self.call("go-to-root", "")
    }
    fn chroot_here(&mut self) -> io::Result<()> {
        self.call("chroot", "")
    }
    fn clear_groups(&mut self) -> io::Result<()> {
        self.call("setgroups", "")
    }
    fn setgid(&mut self, gid: u32) -> io::Result<()> {
        self.call("setgid", gid)
    }
    fn setuid(&mut self, uid: u32) -> io::Result<()> {
        self.call("setuid", uid)
    }
    fn retain_capabilities(&mut self) -> io::Result<()> {
        self.call("retain", "")
    }
    fn keep_capabilities(&mut self) -> Result<(), (&'static str, io::Error)> {
        self.call("caps", "").map_err(|e| ("capset failed", e))
    }
    fn selinux(&mut self) -> io::Result<bool> {
        match self.refuse.iter().find(|(refused, _)| *refused == "selinux") {
            Some((_, errno)) => Err(io::Error::from_raw_os_error(*errno)),
            None => Ok(self.selinux),
        }
    }
    fn set_label(&mut self, label: &[u8]) -> io::Result<()> {
        self.call("label", String::from_utf8_lossy(label))
    }
    fn fork(&mut self) -> io::Result<Fork> {
        self.call("fork", "")?;
        Ok(if self.child { Fork::Child } else { Fork::Parent(9) })
    }
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus> {
        self.call("wait", pid)?;
        Ok(ExitStatus::from_raw(self.status))
    }
    fn end_as(&mut self, status: ExitStatus) -> u8 {
        status.code().unwrap_or(99) as u8
    }
    fn exec(&mut self, words: &[&OsStr], environment: Option<&[(OsString, OsString)]>) -> (OsString, io::Error) {
        let _ = self.call("exec", format_args!("{words:?} {environment:?}"));
        (words.first().unwrap_or(&OsStr::new("/bin/sh")).into(), io::Error::from_raw_os_error(2))
    }
}

fn run_on(kernel: &mut Fake, line: &str) -> (u8, String, String) {
    let args: Vec<OsString> = line.split_whitespace().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, kernel, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn calls(kernel: Fake, line: &str) -> Vec<String> {
    let mut kernel = kernel;
    run_on(&mut kernel, line);
    kernel.log
}

const EXEC: &str = "exec [\"true\"] None";

#[test]
fn one_call_enters_the_namespaces_of_a_process() {
    assert_eq!(calls(Fake::default(), "-t 5 -u -i true"), ["process 5 = 1", "setns 1 0xc000000", EXEC]);
    // Files come after it, and the last way to name a namespace counts.
    assert_eq!(
        calls(Fake::default(), "-t 5 --uts=f -u -n true"),
        ["open f = 1", "process 5 = 2", "setns 2 0x40000000", "setns 1 0x4000000", EXEC]
    );
    // An older kernel has the files alone.
    let old = || Fake { refuse: vec![("process", 38)], ..Fake::default() };
    assert_eq!(
        calls(old(), "-t 5 -u -m true"),
        ["process 5 = 1", "open /proc/5/ns/uts = 1", "open /proc/5/ns/mnt = 2", "setns 1 0x4000000", "setns 2 0x20000", EXEC]
    );
    let (status, _, err) = run_on(&mut old(), "-t 5 -N 3 true");
    assert_eq!(status, 1);
    assert!(err.starts_with("nsenter: failed to pidfd_open() for 5: "));
}

/// `--all` leaves out what the kernel lacks and the caller's own user
/// namespace.
#[test]
fn all_enters_what_differs_and_exists() {
    let own = calls(Fake { same: true, child: true, ..Fake::default() }, "-t 5 -a true");
    assert_eq!(own, ["same /proc/5/ns/user", "process 5 = 1", "setns 1 0x6e020000", "fork", EXEC]);
    let other = calls(Fake { child: true, ..Fake::default() }, "-t 5 -a -F --preserve-credentials true");
    assert_eq!(other, ["same /proc/5/ns/user", "process 5 = 1", "setns 1 0x6e020000", "setns 1 0x10000000", EXEC]);
}

#[test]
fn a_caller_without_rights_enters_the_user_namespace_first() {
    let refused = |calls| Fake { refuse: calls, ..Fake::default() };
    assert_eq!(
        calls(refused(vec![("setns", EPERM)]), "-t 5 -U -u --net=f --preserve-credentials --keep-caps true"),
        ["open f = 1", "process 5 = 2", "setns 2 0x4000000", "setns 1 0x40000000", "setns 2 0x14000000", "caps", EXEC]
    );
    assert_eq!(
        calls(refused(vec![("setns", EPERM); 2]), "--user=u --uts=f --net=g --preserve-credentials true")[3..],
        ["setns 2 0x4000000", "setns 3 0x40000000", "setns 1 0x10000000", "setns 2 0x4000000", "setns 3 0x40000000", EXEC]
    );
}

/// The caller drops its groups outside, where a namespace may not allow it.
#[test]
fn a_user_namespace_gets_new_credentials() {
    assert_eq!(
        calls(Fake::default(), "-t 5 -U true")[1..],
        ["setgroups", "setns 1 0x10000000", "setgroups", "setgid 0", "setuid 0", EXEC]
    );
    let mut kernel = Fake { refuse: vec![("setgroups", EPERM)], ..Fake::default() };
    run_on(&mut kernel, "-t 5 -U true");
    assert_eq!(kernel.log.last().unwrap(), EXEC);
    let mut kernel = Fake { refuse: vec![("setgroups", EPERM); 2], ..Fake::default() };
    let expected = (1, String::new(), "nsenter: setgroups failed: Operation not permitted\n".into());
    assert_eq!(run_on(&mut kernel, "-t 5 -U true"), expected);
    // Outside a user namespace, the IDs change only on request.
    assert_eq!(calls(Fake::default(), "-t 5 -u -S 3 true")[2..], ["setuid 3", EXEC]);
    assert_eq!(calls(Fake::default(), "-t 5 -u -G 3 true")[2..], ["setgroups", "setgid 3", EXEC]);
    assert_eq!(
        calls(Fake::default(), "-t 5 -u -S follow -G follow true")[1..],
        ["owner /proc/5/", "owner /proc/5/", "setns 1 0x4000000", "setgroups", "setgid 8", "setuid 7", EXEC]
    );
}

/// A change from root to another user empties the permitted set, unless the
/// kernel is told before it: capabilities(7).
#[test]
fn kept_capabilities_outlast_the_change_of_user() {
    assert_eq!(
        calls(Fake::default(), "-t 5 -U -S 1 --keep-caps true")[2..],
        ["setns 1 0x10000000", "setgroups", "setgid 0", "retain", "setuid 1", "caps", EXEC]
    );
    // Root loses nothing.
    assert_eq!(calls(Fake::default(), "-t 5 -U --keep-caps true")[5..], ["setuid 0", "caps", EXEC]);
}

/// The program would run in a namespace or a context of the caller's that it
/// was to leave.
#[test]
fn what_cannot_be_looked_up_is_not_taken_for_absent() {
    for (call, line, message) in [
        ("exists /proc/self/ns/net", "-t 5 -a true", "stat of /proc/self/ns/net failed"),
        ("exists /proc/self/ns/time", "-t 5 -a true", "stat of /proc/self/ns/time failed"),
        ("selinux", "-t 5 -u -Z true", "cannot tell whether SELinux is running"),
    ] {
        let mut kernel = Fake { refuse: vec![(call, EACCES)], ..Fake::default() };
        let expected = (1, String::new(), format!("nsenter: {message}: Permission denied\n"));
        assert_eq!(run_on(&mut kernel, line), expected, "{line}");
        assert!(!kernel.log.iter().any(|call| call.starts_with("setns") || call.starts_with("exec")), "{line}");
    }
}

/// Without /proc no namespace has a file, which says nothing about the kernel.
/// The one that is named must not be entered alone.
#[test]
fn all_needs_the_list_of_namespaces() {
    let mut kernel = Fake { unmounted: true, ..Fake::default() };
    let expected = "nsenter: cannot open /proc/self/ns: No such file or directory\n";
    assert_eq!(run_on(&mut kernel, "-t 5 -a -u true"), (1, String::new(), expected.into()));
    assert!(kernel.log.is_empty(), "{:?}", kernel.log);
}

#[test]
fn directories_are_open_before_the_namespaces_change() {
    assert_eq!(
        calls(Fake::default(), "-t 5 -m -r -w true"),
        ["process 5 = 1", "open /proc/5/root = 2", "open /proc/5/cwd = 3", "setns 1 0x20000", "go 2", "chroot", "go-to-root", "go 3", EXEC]
    );
    // Without --wd, the current directory stays.
    assert_eq!(
        calls(Fake::default(), "-t 5 -u --root=d true")[1..],
        ["open d = 2", "setns 1 0x4000000", "open . = 3", "go 2", "chroot", "go-to-root", "go 3", EXEC]
    );
    assert_eq!(
        calls(Fake::default(), "-t 5 -u --root=d --wdns=e true")[1..],
        ["open d = 2", "setns 1 0x4000000", "go 2", "chroot", "go-to-root", "open e = 3", "go 3", EXEC]
    );
}

#[test]
fn the_program_takes_on_more_of_the_target() {
    assert_eq!(
        calls(Fake { selinux: true, ..Fake::default() }, "-t 5 -N 4 -e -c -Z true"),
        [
            "process 5 = 1",
            "read /proc/5/environ",
            "read /proc/5/cgroup",
            "open-to-write /sys/fs/cgroup/a/b/cgroup.procs = 2",
            "read /proc/5/attr/current",
            "take 1 4 = 3",
            "network 3 = 4",
            "setns 4 0x40000000",
            "write 2 0",
            "label label",
            "exec [\"true\"] Some([(\"A\", \"1\"), (\"B\", \"=2\")])",
        ]
    );
    let expected = "nsenter: --join-cgroup is only supported in cgroup v2\n";
    assert_eq!(run_on(&mut Fake { old_cgroups: true, ..Fake::default() }, "-t 5 -u -c true").2, expected);
    // Without SELinux there is no context to follow.
    assert_eq!(calls(Fake::default(), "-t 5 -u -Z true").len(), 3);
}

#[test]
fn a_parent_is_found_from_the_user_namespace_or_the_first_other() {
    assert_eq!(
        calls(Fake::default(), "-t 5 -u --user-parent --preserve-credentials true")[1..],
        ["open /proc/5/ns/uts = 2", "owning 2 = 3", "owning 3 = 4", "setns 1 0x4000000", "setns 4 0x10000000", EXEC]
    );
    assert_eq!(calls(Fake::default(), "-t 5 -u -U --user-parent true")[1], "open /proc/5/ns/user = 2");
    assert_eq!(calls(Fake::default(), "--uts=f --user-parent true")[1], "owning 1 = 2");
}

#[test]
fn a_pid_namespace_takes_a_child() {
    let mut kernel = Fake { status: 7 << 8, ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "-t 5 -p true").0, 7);
    assert_eq!(kernel.log[2..], ["fork", "wait 9"]);
    assert_eq!(calls(Fake::default(), "-t 5 -p -F true")[2..], [EXEC]);
}

#[test]
fn a_refused_step_runs_nothing() {
    for (call, line, message) in [
        ("setns", "-t 5 -u true", "reassociate to namespaces failed"),
        ("setns", "--uts=f true", "reassociate to namespace 'ns/uts' failed"),
        ("setns 1 0x10000000", "--user=u true", "reassociate to namespace 'ns/user' failed"),
        ("open", "--uts=f true", "cannot open f"),
        ("same", "-t 5 -a true", "stat of /proc/5/ns/user failed"),
        ("take", "-t 5 -N 4 true", "cannot copy descriptor 4 of the target"),
        ("network", "-t 5 -N 4 true", "cannot find the network of descriptor 4"),
        ("owning", "-t 5 --user-parent true", "failed to open parent namespace"),
        ("chroot", "-t 5 -u -r true", "chroot failed"),
        ("go", "-t 5 -u -r true", "change directory by root file descriptor failed"),
        ("go", "-t 5 -u -w true", "change directory by working directory file descriptor failed"),
        ("write", "-t 5 -u -c true", "cannot join the cgroup of the target"),
        ("fork", "-t 5 -p true", "fork failed"),
        ("setgroups", "-t 5 -u -G 5 true", "setgroups failed"),
        ("setgid", "-t 5 -u -G 5 true", "setgid() failed"),
        ("setuid", "-t 5 -u -S 5 true", "setuid() failed"),
        ("caps", "-t 5 -U --keep-caps true", "capset failed"),
        ("retain", "-t 5 -U -S 1 --keep-caps true", "prctl(PR_SET_KEEPCAPS) failed"),
    ] {
        let mut kernel = Fake { refuse: vec![(call, EPERM)], ..Fake::default() };
        let expected = (1, String::new(), format!("nsenter: {message}: Operation not permitted\n"));
        assert_eq!(run_on(&mut kernel, line), expected, "{line}");
        assert!(!kernel.log.iter().any(|call| call.starts_with("exec")), "{line}");
    }
}

#[test]
fn help_and_version() {
    assert_eq!(run_on(&mut Fake::default(), "-h"), (0, HELP.into(), String::new()));
    let version = format!("{}\n", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
    assert_eq!(run_on(&mut Fake::default(), "--version"), (0, version, String::new()));
}
