//! What a capture cannot show: the calls and their order in each process, a
//! kernel that refuses one or lacks it, and the help and version output. The
//! texts are those of util-linux 2.41.5's unshare, observed as a black box in
//! the pinned image (tools/bcapture/linux.Dockerfile).
use super::*;
use std::os::unix::process::ExitStatusExt;

#[derive(Default)]
struct Fake {
    log: Vec<String>,
    /// A call that fails, with its error number.
    refuse: Option<(&'static str, i32)>,
    /// What each fork returns, from the first on: 0 in the child.
    forks: Vec<i32>,
    /// The gates that nobody will open.
    shut: Vec<usize>,
    gates: usize,
    /// The wait status of a child, in the form of wait(2).
    status: i32,
    ids: (u32, u32),
    shell: Option<&'static str>,
}

const EPERM: i32 = 1;

impl Fake {
    fn call(&mut self, name: &'static str, detail: impl std::fmt::Display) -> io::Result<()> {
        self.log.push(format!("{name} {detail}").trim_end().into());
        match self.refuse {
            Some((refused, errno)) if refused == name => Err(io::Error::from_raw_os_error(errno)),
            _ => Ok(()),
        }
    }
}
impl Accounts for Fake {
    fn user(&self, name: &OsStr) -> Option<User> {
        (name == "games").then(|| User { uid: 5, ..User::default() })
    }
    fn user_by_id(&self, uid: u32) -> Option<User> {
        (uid == 1000).then(|| User { name: "me".into(), uid, ..User::default() })
    }
    fn group(&self, _: &OsStr) -> Option<u32> {
        None
    }
    fn groups(&self, _: &User) -> io::Result<Vec<u32>> {
        unreachable!()
    }
}
impl Kernel for Fake {
    fn pid(&mut self) -> i32 {
        77
    }
    fn ids(&mut self) -> io::Result<(u32, u32)> {
        Ok(self.ids)
    }
    fn unshare(&mut self, flags: u32) -> io::Result<()> {
        self.call("unshare", format_args!("{flags:#x}"))
    }
    fn fork(&mut self) -> io::Result<Fork> {
        self.call("fork", "")?;
        Ok(match self.forks.remove(0) {
            0 => Fork::Child,
            pid => Fork::Parent(pid),
        })
    }
    fn wait(&mut self, pid: i32) -> io::Result<ExitStatus> {
        self.call("wait", pid)?;
        Ok(ExitStatus::from_raw(self.status))
    }
    fn gate(&mut self) -> io::Result<usize> {
        self.gates += 1;
        Ok(self.gates - 1)
    }
    fn open(&mut self, gate: usize) {
        self.log.push(format!("open {gate}"));
    }
    fn pass(&mut self, gate: usize) -> bool {
        self.log.push(format!("pass {gate}"));
        !self.shut.contains(&gate)
    }
    fn hold(&mut self, signals: &[Signal]) -> io::Result<()> {
        self.call("hold", format_args!("{:?}", signals.iter().map(|signal| signal.number()).collect::<Vec<_>>()))
    }
    fn release(&mut self) -> io::Result<()> {
        self.call("release", "")
    }
    fn end_as(&mut self, status: ExitStatus) -> u8 {
        self.log.push(format!("end {:?}", status.signal()));
        status.code().unwrap_or(99) as u8
    }
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()> {
        self.call("death", signal)
    }
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        self.call("read", path)?;
        Ok(if path.starts_with("/etc") { "me:300:40\n" } else { "0 1000 1\n1 5000 9\n" }.into())
    }
    fn write(&mut self, path: &str, bytes: &[u8]) -> Result<(), (bool, io::Error)> {
        self.call("write", format_args!("{path} {}", String::from_utf8_lossy(bytes))).map_err(|e| (true, e))
    }
    fn mount(&mut self, source: &str, target: &OsStr, kind: &str, flags: u64) -> io::Result<()> {
        self.call("mount", format_args!("{source} {} {kind} {flags:#x}", target.to_string_lossy()))
    }
    fn chroot(&mut self, path: &OsStr) -> io::Result<()> {
        self.call("chroot", path.to_string_lossy())
    }
    fn chdir(&mut self, path: &OsStr) -> io::Result<()> {
        self.call("chdir", path.to_string_lossy())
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
    fn run(&mut self, words: &[OsString]) -> io::Result<ExitStatus> {
        self.call("run", words.join(OsStr::new(" ")).to_string_lossy())?;
        Ok(ExitStatus::from_raw(self.status))
    }
    fn shell(&mut self) -> Option<OsString> {
        self.shell.map(OsString::from)
    }
    fn exec(&mut self, words: &[&OsStr]) -> io::Error {
        let _ = self.call("exec", words.join(OsStr::new(" ")).to_string_lossy());
        io::Error::from_raw_os_error(2)
    }
    fn exec_shell(&mut self, path: &OsStr) -> io::Error {
        let _ = self.call("exec-shell", path.to_string_lossy());
        io::Error::from_raw_os_error(13)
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

#[test]
fn one_process_maps_itself_and_prepares_the_program() {
    assert_eq!(
        calls(Fake { ids: (1000, 100), ..Fake::default() }, "-r -T --monotonic 5 --boottime -6 -R d -w e -S 1 -G 2 --mount-proc --keep-caps true"),
        [
            "unshare 0x10020080",
            "write /proc/self/setgroups deny",
            "write /proc/self/uid_map 0 1000 1",
            "write /proc/self/gid_map 0 100 1",
            "write /proc/self/timens_offsets monotonic 5 0",
            "write /proc/self/timens_offsets boottime -6 0",
            "mount none /  0x44000",
            "chroot d",
            "chdir e",
            "mount proc /proc proc 0xe",
            "setgroups",
            "setgid 2",
            // A change from root to another user empties the permitted set,
            // unless the kernel is told before it: capabilities(7).
            "retain",
            "setuid 1",
            "caps",
            "exec true",
        ]
    );
    // The new proc never spreads, and --keep-caps needs a user namespace.
    assert_eq!(
        calls(Fake::default(), "--mount-proc=p --propagation shared --keep-caps true"),
        ["unshare 0x20000", "mount none /  0x104000", "mount none p  0x44000", "mount proc p proc 0xe", "exec true"]
    );
    assert_eq!(calls(Fake::default(), "--propagation shared true"), ["unshare 0x0", "exec true"]);
    // The last option for the caller's own ID counts.
    let map = |line| calls(Fake { ids: (1000, 100), ..Fake::default() }, line)[2].clone();
    assert_eq!(map("-r -c true"), "write /proc/self/uid_map 1000 1000 1");
    assert_eq!(map("-c --map-user games true"), "write /proc/self/uid_map 5 1000 1");
}

#[test]
fn a_helper_outside_maps_ranges_and_keeps_namespaces() {
    let line = "--mount=a --uts=b --pid=c -f --map-users=0:0:10 --map-user=3 --map-groups 0:7:2 true";
    let helper = [
        "fork",
        "pass 0",
        "write /proc/77/uid_map 3 0 1\n0 1 3\n4 4 6",
        "write /proc/77/gid_map 0 7 2",
        "mount /proc/77/ns/mnt a  0x1000",
        "mount /proc/77/ns/uts b  0x1000",
        "open 1",
        // The PID namespace can be kept once its first process is there.
        "pass 0",
        "mount /proc/77/ns/pid_for_children c  0x1000",
        "open 1",
    ];
    assert_eq!(calls(Fake { forks: vec![0], ..Fake::default() }, line), helper);
    assert_eq!(
        calls(Fake { forks: vec![8, 9], ..Fake::default() }, line),
        ["fork", "unshare 0x34020000", "open 0", "pass 1", "hold [2, 15]", "fork", "open 0", "pass 1", "open 2", "wait 9", "end None"]
    );
    assert_eq!(
        calls(Fake { forks: vec![8, 0], ..Fake::default() }, line)[4..],
        ["hold [2, 15]", "fork", "release", "pass 2", "mount none /  0x44000", "exec true"]
    );
}

#[test]
fn a_process_whose_partner_failed_stops_without_a_word() {
    // The helper failed, with status 3, and has said why.
    let mut kernel = Fake { forks: vec![8], shut: vec![1], status: 3 << 8, ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "--uts=b true"), (3, String::new(), String::new()));
    assert_eq!(kernel.log.last().unwrap(), "wait 8");
    // The helper's caller failed.
    let mut kernel = Fake { forks: vec![0], shut: vec![0], ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "--uts=b true"), (1, String::new(), String::new()));
    // The parent died before the child asked for a signal at that moment.
    let mut kernel = Fake { forks: vec![0], shut: vec![0], ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "--kill-child true"), (1, String::new(), String::new()));
    assert_eq!(kernel.log, ["unshare 0x0", "hold [2]", "fork", "release", "death 9", "pass 0"]);
}

#[test]
fn only_root_writes_the_ranges_itself() {
    let mut kernel = Fake { forks: vec![0], ids: (1000, 100), ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "-r --map-auto true").0, 0);
    assert_eq!(
        kernel.log,
        [
            "read /etc/subuid",
            "read /etc/subgid",
            "fork",
            "pass 0",
            "run newuidmap 77 0 1000 1 1 300 39",
            "run newgidmap 77 0 100 1 1 300 39",
            "open 1",
        ]
    );
    let run = |line: &str| calls(Fake { forks: vec![0], ids: (1000, 100), ..Fake::default() }, line)[3].clone();
    assert_eq!(run("--map-users subids true"), "run newuidmap 77 300 300 40");
    // The IDs of the caller's own namespace, whatever they are outside it.
    assert_eq!(run("--map-users all true"), "run newuidmap 77 0 0 1 1 1 9");
    let mut kernel = Fake { forks: vec![0], ids: (1000, 100), status: 3 << 8, ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "--map-auto true"), (3, String::new(), String::new()));
    assert_eq!(kernel.log.last().unwrap(), "run newuidmap 77 0 300 40");
    let mut kernel = Fake { forks: vec![0], ids: (1000, 100), refuse: Some(("run", 2)), ..Fake::default() };
    let message = "unshare: failed to execute newuidmap: No such file or directory\n";
    assert_eq!(run_on(&mut kernel, "--map-auto true"), (127, String::new(), message.into()));
}

#[test]
fn a_child_carries_the_signal_across_a_change_of_user() {
    let log = calls(Fake { forks: vec![0], ..Fake::default() }, "--kill-child=TERM -S 5 true");
    assert_eq!(log[3..], ["release", "death 15", "pass 0", "setuid 5", "death 15", "exec true"]);
    let mut kernel = Fake { forks: vec![9], status: 7 << 8, ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "-f true").0, 7);
    let log = calls(Fake { forks: vec![9], status: 15, ..Fake::default() }, "-f true");
    assert_eq!(log.last().unwrap(), "end Some(15)");
}

#[test]
fn interpreters_are_registered_on_both_sides_of_a_new_root() {
    let binfmt = "mount binfmt_misc /proc/sys/fs/binfmt_misc binfmt_misc 0xe";
    let register = "write /proc/sys/fs/binfmt_misc/register :x:";
    let private = "mount none /  0x44000";
    let proc = "mount proc /proc proc 0xe";
    assert_eq!(calls(Fake::default(), "-l :x: true"), ["unshare 0x10020000", private, proc, binfmt, register, "exec true"]);
    assert_eq!(
        calls(Fake::default(), "-l :x: -R d true"),
        ["unshare 0x10020000", private, binfmt, register, "chroot d", "chdir /", proc, binfmt, "exec true"]
    );
    assert_eq!(
        calls(Fake::default(), "--mount-binfmt=b true"),
        ["unshare 0x10020000", private, "mount binfmt_misc b binfmt_misc 0xe", "exec true"]
    );
}

#[test]
fn a_refused_step_runs_nothing() {
    for (call, line, message) in [
        ("unshare", "-u true", "unshare failed"),
        ("fork", "-f true", "fork failed"),
        ("mount", "-m true", "cannot change root filesystem propagation"),
        ("chroot", "-R d true", "cannot change root directory to 'd'"),
        ("chdir", "-w d true", "cannot chdir to 'd'"),
        ("setgroups", "-G 5 true", "setgroups failed"),
        ("setgid", "-G 5 true", "setgid() failed"),
        ("setuid", "-S 5 true", "setuid() failed"),
        ("caps", "-r --keep-caps true", "capset failed"),
        ("retain", "-U -S 1 --keep-caps true", "prctl(PR_SET_KEEPCAPS) failed"),
        ("death", "--kill-child true", "prctl failed"),
        ("write", "-U --setgroups deny true", "write failed /proc/self/setgroups"),
        ("write", "-T --monotonic 1 true", "failed to write to /proc/self/timens_offsets"),
        ("write", "--map-users 0:0:1 true", "failed to write /proc/77/uid_map"),
        ("mount", "--uts=b true", "mount /proc/77/ns/uts on b failed"),
        ("read", "--map-auto true", "could not open '/etc/subuid'"),
    ] {
        let mut kernel = Fake { refuse: Some((call, EPERM)), forks: vec![0], ..Fake::default() };
        let expected = (1, String::new(), format!("unshare: {message}: Operation not permitted\n"));
        assert_eq!(run_on(&mut kernel, line), expected, "{line}");
        assert!(!kernel.log.iter().any(|call| call.starts_with("exec")), "{line}");
    }
}

#[test]
fn without_a_program_a_login_shell_starts() {
    let mut kernel = Fake::default();
    let expected = "unshare: failed to execute /bin/sh: Permission denied\n";
    assert_eq!(run_on(&mut kernel, ""), (126, String::new(), expected.into()));
    assert_eq!(kernel.log, ["unshare 0x0", "exec-shell /bin/sh"]);
    assert_eq!(calls(Fake { shell: Some("/bin/psh"), ..Fake::default() }, "-u")[1], "exec-shell /bin/psh");
}

#[test]
fn help_and_version() {
    assert_eq!(run_on(&mut Fake::default(), "-h"), (0, HELP.into(), String::new()));
    let version = format!("{}\n", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
    assert_eq!(run_on(&mut Fake::default(), "--version"), (0, version, String::new()));
}
