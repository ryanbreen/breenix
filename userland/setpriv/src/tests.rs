//! What a capture cannot show: the changes and their order, a kernel that
//! refuses one or lacks the call, values that cannot be read, and the help and
//! version output. The order of the capability changes, the new environments,
//! and the texts are those of util-linux 2.41.5's setpriv, observed as a black
//! box in the pinned image (tools/bcapture/linux.Dockerfile).
use super::*;
use std::cell::RefCell;

struct Fake {
    log: RefCell<Vec<String>>,
    /// A call that fails, with its error number.
    refuse: Option<(&'static str, i32)>,
    ids: [[u32; 3]; 2],
    sets: Capabilities,
    bounding: u64,
    ambient: u64,
    capabilities: u32,
    /// The capability whose lookup fails, with the error number.
    unreadable: Option<(u32, i32)>,
    signal: i32,
    merged: bool,
}
impl Default for Fake {
    fn default() -> Self {
        let sets = Capabilities { effective: ALL, permitted: ALL, inheritable: 0 };
        Self {
            log: RefCell::default(),
            refuse: None,
            ids: [[0; 3]; 2],
            sets,
            bounding: ALL,
            ambient: 0,
            capabilities: 41,
            unreadable: None,
            signal: 0,
            merged: true,
        }
    }
}

const ALL: u64 = (1 << 41) - 1;
const EPERM: i32 = 1;
const EACCES: i32 = 13;
const EINVAL: i32 = 22;
const ENOSYS: i32 = if cfg!(target_os = "linux") { 38 } else { 78 };

impl Fake {
    fn call(&self, name: &'static str, detail: impl std::fmt::Debug) -> io::Result<()> {
        self.log.borrow_mut().push(format!("{name} {detail:?}"));
        self.check(name)
    }
    fn check(&self, name: &str) -> io::Result<()> {
        match self.refuse {
            Some((refused, errno)) if refused == name => Err(io::Error::from_raw_os_error(errno)),
            _ => Ok(()),
        }
    }
}
impl Accounts for Fake {
    fn user(&self, name: &OsStr) -> Option<User> {
        [0, 5].into_iter().filter_map(|uid| self.user_by_id(uid)).find(|user| user.name == name)
    }
    fn user_by_id(&self, uid: u32) -> Option<User> {
        let user = |name: &str, home: &str, shell: &str, gid| User { name: name.into(), uid, gid, home: home.into(), shell: shell.into() };
        match uid {
            0 => Some(user("root", "/root", "/bin/bash", 0)),
            5 => Some(user("games", "/usr/games", "", 60)),
            _ => None,
        }
    }
    fn group(&self, name: &OsStr) -> Option<u32> {
        (name == "tty").then_some(5)
    }
    fn groups(&self, user: &User) -> io::Result<Vec<u32>> {
        Ok(vec![user.gid, 100])
    }
}
impl Kernel for Fake {
    fn ids(&mut self, group: bool) -> io::Result<[u32; 3]> {
        Ok(self.ids[usize::from(group)])
    }
    fn set_ids(&mut self, group: bool, ids: [u32; 3]) -> io::Result<()> {
        self.call(if group { "gids" } else { "uids" }, ids)
    }
    fn supplementary(&mut self) -> io::Result<Vec<u32>> {
        Ok(vec![0, 7])
    }
    fn set_supplementary(&mut self, groups: &[u32]) -> io::Result<()> {
        self.call("groups", groups)
    }
    fn no_new_privs(&mut self) -> io::Result<bool> {
        self.check("read-privs").map(|()| true)
    }
    fn set_no_new_privs(&mut self) -> io::Result<()> {
        self.call("no-new-privs", ())
    }
    fn keep_capabilities(&mut self) -> io::Result<()> {
        self.call("keep", ())
    }
    fn capabilities(&mut self) -> io::Result<Capabilities> {
        self.check("capget").map(|()| self.sets)
    }
    fn set_capabilities(&mut self, sets: Capabilities) -> io::Result<()> {
        self.sets = sets;
        self.call("capset", (sets.effective, sets.permitted, sets.inheritable))
    }
    fn holds(&mut self, set: Set, capability: u32) -> io::Result<bool> {
        self.check("holds")?;
        if let Some((_, errno)) = self.unreadable.filter(|(unreadable, _)| *unreadable == capability) {
            return Err(io::Error::from_raw_os_error(errno));
        }
        if capability >= self.capabilities {
            return Err(io::Error::from_raw_os_error(EINVAL));
        }
        let bits = if set == Set::Bounding { self.bounding } else { self.ambient };
        Ok(bits & 1 << capability != 0)
    }
    fn drop_bounding(&mut self, capability: u32) -> io::Result<()> {
        self.call("drop", capability)
    }
    fn set_ambient(&mut self, capability: u32, on: bool) -> io::Result<()> {
        self.call("ambient", (capability, on))
    }
    fn securebits(&mut self) -> io::Result<u32> {
        Ok(KEEP_CAPS | 1 << 2)
    }
    fn set_securebits(&mut self, bits: u32) -> io::Result<()> {
        self.call("securebits", bits)
    }
    fn death_signal(&mut self) -> io::Result<i32> {
        Ok(self.signal)
    }
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()> {
        self.call("death", signal)
    }
    fn set_tracer(&mut self, pid: i32) -> io::Result<()> {
        self.call("tracer", pid)
    }
    fn selinux(&mut self) -> io::Result<bool> {
        self.check("selinux").map(|()| true)
    }
    fn apparmor(&mut self) -> bool {
        true
    }
    fn set_label(&mut self, label: &OsStr) -> io::Result<()> {
        self.call("label", label)
    }
    fn open(&mut self, path: &OsStr) -> io::Result<File> {
        self.call("open", path)?;
        File::open("/dev/null")
    }
    fn landlock(&mut self, denied: u64, allowed: &[(u64, File)]) -> Result<(), (&'static str, io::Error)> {
        let allowed: Vec<_> = allowed.iter().map(|rule| rule.0).collect();
        self.call("landlock", (denied, allowed)).map_err(|e| ("landlock_restrict_self failed", e))
    }
    fn read(&mut self, path: &OsStr) -> io::Result<Vec<u8>> {
        self.call("read", path)?;
        Ok(vec![0; if path == "short" { 7 } else { 16 }])
    }
    fn filter(&mut self, program: &[Instruction]) -> io::Result<()> {
        self.call("filter", program.len())
    }
    fn terminal(&mut self) -> Option<OsString> {
        Some("vt100".into())
    }
    fn merged(&mut self) -> bool {
        self.merged
    }
    fn exec(&mut self, words: &[&OsStr], environment: Option<&[(OsString, OsString)]>) -> io::Error {
        let environment = environment.map(|entries| {
            let entry = |(name, value): &(OsString, OsString)| format!("{}={}", name.to_string_lossy(), value.to_string_lossy());
            entries.iter().map(entry).collect::<Vec<_>>().join(" ")
        });
        let _ = self.call("exec", (words, environment));
        io::Error::from_raw_os_error(2)
    }
}

fn run_on(kernel: &mut Fake, line: &str) -> (u8, String, String) {
    let args: Vec<OsString> = line.split_whitespace().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, kernel, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn calls(line: &str) -> Vec<String> {
    let mut kernel = Fake::default();
    let (status, _, err) = run_on(&mut kernel, line);
    assert_eq!((status, err.as_str()), (127, "setpriv: failed to execute true: No such file or directory\n"), "{line}");
    let mut log = kernel.log.into_inner();
    assert!(log.pop().unwrap().starts_with("exec"), "{line}");
    log
}

#[test]
fn changes_come_in_an_order_that_keeps_the_rights_they_need() {
    assert_eq!(
        calls("--reuid games --regid tty --init-groups --inh-caps=+chown --ambient-caps=+chown --bounding-set=-kill --securebits=+noroot --pdeathsig TERM --no-new-privs true"),
        [
            "no-new-privs ()".to_string(),
            "keep ()".into(),
            "uids [5, 5, 5]".into(),
            format!("capset ({ALL}, {ALL}, 0)"),
            "gids [5, 5, 5]".into(),
            "groups [60, 100]".into(),
            // no_setuid_fixup and keep_caps were set already.
            "securebits 21".into(),
            "drop 5".into(),
            format!("capset ({ALL}, {ALL}, 1)"),
            "ambient (0, true)".into(),
            "death 15".into(),
        ]
    );
    assert_eq!(calls("--ruid 5 true")[1], "uids [5, 0, 0]");
    assert_eq!(calls("--euid 5 true")[1], "uids [0, 5, 5]");
    assert_eq!(calls("--rgid 5 --keep-groups true"), ["gids [5, 0, 0]"]);
    assert_eq!(calls("--groups 7,tty true"), ["groups [7, 5]"]);
    assert_eq!(calls("--clear-groups true"), ["groups []"]);
    assert_eq!(calls("--pdeathsig keep true"), ["death 0"]);
    assert_eq!(calls("--ptracer any --selinux-label x true"), ["label \"x\"", "tracer -1"]);
}

/// Where capabilities cannot outlast a change of user, that change is last.
#[test]
fn a_kernel_without_capabilities_changes_the_user_last() {
    let mut kernel = Fake { refuse: Some(("keep", EINVAL)), ..Fake::default() };
    run_on(&mut kernel, "--reuid 5 --regid 5 --clear-groups true");
    let log = kernel.log.into_inner();
    assert_eq!(log[..4], ["keep ()", "gids [5, 5, 5]", "groups []", "uids [5, 5, 5]"]);
}

#[test]
fn a_refused_change_runs_nothing() {
    for (call, line, message) in [
        ("uids", "--reuid 5 true", "setresuid failed"),
        ("gids", "--regid 5 --clear-groups true", "setresgid failed"),
        ("groups", "--clear-groups true", "setgroups failed"),
        ("drop", "--bounding-set=-all true", "apply bounding set"),
        ("capset", "--inh-caps=+chown true", "apply capabilities"),
        ("securebits", "--securebits=+noroot true", "set process securebits failed"),
        ("tracer", "--ptracer 1 true", "set ptracer"),
        ("death", "--pdeathsig clear true", "set pdeathsig failed"),
        ("no-new-privs", "--nnp true", "disallow granting new privileges failed"),
        ("landlock", "--landlock-access fs true", "landlock_restrict_self failed"),
        ("filter", "--seccomp-filter f true", "Could not load seccomp filter"),
        ("read", "--seccomp-filter f true", "cannot open f"),
        ("label", "--selinux-label x true", "cannot set the SELinux label"),
    ] {
        let mut kernel = Fake { refuse: Some((call, EPERM)), ..Fake::default() };
        let expected = (127, String::new(), format!("setpriv: {message}: Operation not permitted\n"));
        assert_eq!(run_on(&mut kernel, line), expected, "{line}");
        assert!(!kernel.log.borrow().iter().any(|call| call.starts_with("exec")), "{line}");
    }
    // The program runs without an ambient capability it cannot have.
    let mut kernel = Fake { refuse: Some(("ambient", EPERM)), ..Fake::default() };
    run_on(&mut kernel, "--ambient-caps=+chown true");
    assert!(kernel.log.borrow().last().unwrap().starts_with("exec"));
    assert_eq!(run_on(&mut Fake::default(), "--apparmor-profile x true").2, "setpriv: this build cannot set an AppArmor profile\n");
    assert_eq!(run_on(&mut Fake::default(), "--seccomp-filter short true").2, "setpriv: invalid filter\n");
}

#[test]
fn limits_on_the_process_come_last_and_imply_no_new_privs() {
    assert_eq!(
        calls("--seccomp-filter f --landlock-access fs:write-file,read-f --landlock-access fs:read-dir --landlock-rule path-beneath:write-file:/a:b true"),
        ["open \"/a:b\"", "read \"f\"", "no-new-privs ()", "landlock (14, [2])", "filter 2"]
    );
    assert_eq!(calls("--landlock-access fs true")[1], "landlock (32767, [])");
    // A rule for nothing denied changes nothing.
    assert_eq!(calls("--landlock-rule path-beneath:execute:/ true"), ["open \"/\""]);
}

/// The names that a list of capabilities may use, and what a kernel with
/// other ones makes of them.
#[test]
fn capabilities_go_by_the_kernels_count() {
    let edit = |on, off| Ok(Edit { on, off });
    let parse = |list: &str, count| capabilities(OsStr::new(list), count);
    assert_eq!(parse("+chown,-KILL,+cap_1", 41), edit(3, 32));
    assert_eq!(parse("-all,+chown", 41), edit(1, ALL & !1));
    assert_eq!(parse("+all", 43), edit((1 << 43) - 1, 0));
    assert_eq!(parse("+cap_42", 43), edit(1 << 42, 0));
    for name in ["cap_41", "0", "cap_chown", "", "cap_", "cap_+1", "chöwn"] {
        assert_eq!(parse(&format!("+{name}"), 41), Err(format!("unknown capability \"{name}\"")));
    }
    assert_eq!(parse("+bpf", 38), Err("unknown capability \"bpf\"".into()));
    let mut kernel = Fake { capabilities: 42, ..Fake::default() };
    assert!(run_on(&mut kernel, "--list-caps").1.ends_with("\nbpf\ncheckpoint_restore\ncap_41\n"));
    // A kernel that cannot say gets the names of capabilities(7).
    let mut kernel = Fake { refuse: Some(("holds", ENOSYS)), ..Fake::default() };
    assert_eq!(run_on(&mut kernel, "--list-caps").1.lines().count(), 41);
}

/// Only EINVAL says that a capability does not exist. After any other error the
/// ones past it are unknown, and a program that ran would keep them.
#[test]
fn a_capability_that_cannot_be_read_ends_the_run() {
    let message = "setpriv: cannot read the capability bounding set: Operation not permitted\n";
    for unreadable in [0, 7] {
        for (line, status) in [
            ("--bounding-set=-all true", 127),
            ("--ambient-caps=-all true", 127),
            ("--inh-caps=-all --reuid 5 true", 127),
            ("--list-caps", 1),
        ] {
            let mut kernel = Fake { unreadable: Some((unreadable, EPERM)), ..Fake::default() };
            assert_eq!(run_on(&mut kernel, line), (status, String::new(), message.into()), "{line}");
            assert!(kernel.log.borrow().is_empty(), "{line}");
        }
    }
    // The rest needs no count, and the dump shows what it can.
    let mut kernel = Fake { unreadable: Some((7, EPERM)), ..Fake::default() };
    run_on(&mut kernel, "--nnp true");
    assert!(kernel.log.borrow().last().unwrap().starts_with("exec"));
    let (status, out, _) = run_on(&mut kernel, "-d");
    assert_eq!(status, 1);
    assert!(out.contains("\nCapability bounding set: [unknown]\n"));
}

#[test]
fn a_label_needs_an_answer_about_selinux() {
    let mut kernel = Fake { refuse: Some(("selinux", EACCES)), ..Fake::default() };
    let expected = "setpriv: cannot tell whether SELinux is running: Permission denied\n";
    assert_eq!(run_on(&mut kernel, "--selinux-label x true"), (127, String::new(), expected.into()));
}

#[test]
fn a_new_environment_comes_from_the_account() {
    let environment = |line: &str, merged| {
        let mut kernel = Fake { merged, ..Fake::default() };
        run_on(&mut kernel, line);
        let call = kernel.log.into_inner().pop().unwrap();
        call.split('"').nth(3).unwrap().to_string()
    };
    let root = "TERM=vt100 SHELL=/bin/bash HOME=/root USER=root LOGNAME=root PATH=/usr/local/sbin:/usr/local/bin";
    assert_eq!(environment("--reset-env true", true), format!("{root}:/usr/sbin:/usr/bin"));
    assert_eq!(environment("--reset-env true", false), format!("{root}:/sbin:/bin:/usr/sbin:/usr/bin"));
    // An ID without an account leaves the caller's.
    assert_eq!(environment("--reuid 12345 --reset-env true", true), format!("{root}:/usr/sbin:/usr/bin"));
    let games = "TERM=vt100 SHELL=/bin/sh HOME=/usr/games USER=games LOGNAME=games PATH=/usr/local/bin";
    assert_eq!(environment("--ruid 5 --reset-env true", true), format!("{games}:/usr/bin"));
    assert_eq!(environment("--ruid 5 --reset-env true", false), format!("{games}:/bin:/usr/bin"));
}

#[test]
fn the_dump_names_what_is_set() {
    let mut kernel = Fake { ids: [[1, 2, 3], [4, 5, 6]], bounding: 1 | 1 << 40, signal: 15, ..Fake::default() };
    kernel.sets = Capabilities { effective: 2, permitted: 3, inheritable: 0 };
    let expected = "uid: 1\neuid: 2\nsuid: 3\ngid: 4\negid: 5\nsgid: 6\nSupplementary groups: 0,7\nno_new_privs: 1
Effective capabilities: dac_override\nPermitted capabilities: chown,dac_override\nInheritable capabilities: [none]
Ambient capabilities: [none]\nCapability bounding set: chown,checkpoint_restore
Securebits: no_setuid_fixup,keep_caps\nParent death signal: TERM\n";
    assert_eq!(run_on(&mut kernel, "-ddd"), (0, expected.into(), String::new()));
    // A value that cannot be read is an error, and the others still show.
    kernel.refuse = Some(("read-privs", 38));
    let (status, out, err) = run_on(&mut kernel, "-d");
    assert_eq!((status, out.lines().count()), (1, 11));
    assert!(out.contains("\nno_new_privs: [unknown]\n"));
    #[cfg(target_os = "linux")]
    assert_eq!(err, "setpriv: cannot read 'no_new_privs': Function not implemented\n");
    #[cfg(not(target_os = "linux"))]
    assert!(err.starts_with("setpriv: cannot read 'no_new_privs': "));
}

/// The reference takes these and leaves the user as it is, which is root.
#[test]
fn a_number_that_is_no_id_is_refused() {
    for text in ["-1", "4294967295", "99999999999"] {
        let (status, _, err) = run_on(&mut Fake::default(), &format!("--reuid {text} true"));
        assert_eq!((status, err), (1, format!("setpriv: failed to parse reuid: '{text}': Numerical result out of range\n")));
    }
}

#[test]
fn help_and_version() {
    assert_eq!(run_on(&mut Fake::default(), "-h"), (0, HELP.into(), String::new()));
    let version = format!("{}\n", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
    assert_eq!(run_on(&mut Fake::default(), "--version"), (0, version, String::new()));
}
