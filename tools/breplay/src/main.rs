//! Run one suite against a verified, prebuilt command.
#[cfg(test)]
mod backlog;
mod capture;
#[cfg(target_os = "freebsd")]
#[path = "freebsd.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod host;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod job;
mod options;
mod selectors;
mod variants;

use bu_case::{json::Json, Case, Fixture, Stdout, Suite};
#[cfg(target_os = "linux")]
use bu_harness::terminal;
use bu_harness::{
    compare, daemon, process_fixture,
    scratch::{self, remove_scratch, Scratch, SCRATCH_LIMIT},
};
use bu_fixture::peer;
use bu_sys::{process, signal};
use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder, File},
    io::{self, Seek, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{symlink, DirBuilderExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

trait Operation<T> {
    fn op(self, name: &str) -> io::Result<T>;
}
impl<T> Operation<T> for io::Result<T> {
    fn op(self, name: &str) -> io::Result<T> {
        self.map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))
    }
}

enum Outcome {
    Pass,
    Fail(String),
    Unsupported(Reason),
    RefusedName,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Reason {
    Privileged,
    Keyboard,
    Clock,
    Console,
    MissingFacility,
}

impl Reason {
    fn parse(name: &str) -> Option<Self> {
        [
            Self::Privileged,
            Self::Keyboard,
            Self::Clock,
            Self::Console,
            Self::MissingFacility,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == name)
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Privileged => "privileged",
            Self::Keyboard => "keyboard",
            Self::Clock => "clock",
            Self::Console => "console",
            Self::MissingFacility => "host lacks the facility",
        }
    }
}

// The recorder's child uses the host shell and its own nested PTY.
// Only the explicit SHELL fixture selects this profile.
fn recorder_shell(program: &str, case: &Case) -> bool {
    matches!(program, "script" | "scriptlive")
        && (case.id == "default-shell"
            || case.env.get("SHELL").is_some_and(|path| path == "/bin/sh"))
}

fn identity(program: &str) -> bool {
    matches!(program, "whoami" | "groups" | "id" | "logname")
}

// xargs also defaults to echo when the command is omitted. Shell builtins
// and arbitrary operands in other suites do not require a PATH helper.
fn needs_echo(program: &str, case: &Case) -> bool {
    program == "xargs"
        || matches!(
            program,
            "chrt"
                | "find"
                | "flock"
                | "nice"
                | "nohup"
                | "prlimit"
                | "setpgid"
                | "setsid"
                | "stdbuf"
                | "taskset"
                | "timeout"
                | "watch"
        ) && case.argv.iter().any(|arg| arg == "echo")
}

// Only fixed sibling names can reach stage(). Some commands are implicit
// in editor input, pager configuration, or a shell script.
fn helpers(program: &str, case: &Case) -> Vec<&'static str> {
    let mut names = Vec::new();
    if needs_echo(program, case) {
        names.push("echo");
    }
    let candidates: &[&str] = match program {
        "env" => &["nice", "nohup"],
        "nice" | "setsid" => &["true", "false", "tty"],
        "timeout" | "taskset" | "flock" | "xargs" => &["true", "false"],
        "time" => &["true", "false", "sleep"],
        "chroot" => &["id", "touch"],
        "stdbuf" => &["printenv"],
        _ => &[],
    };
    if program == "psh" {
        // Scripts name these in their input, not in argv.
        names.extend(["cat", "env", "kill", "sleep"]);
    }
    for &name in candidates {
        if case.argv.iter().any(|arg| arg == name) {
            names.push(name);
        }
    }
    match (program, case.id.as_str()) {
        ("inetd", "dispatch") => names.push("cat"),
        ("ed", "shell") | ("tar", "command" | "child-ignore" | "child-reset") => names.push("cat"),
        ("sed", "mode" | "permissions") => names.push("stat"),
        ("tar", "check-link") => names.push("ln"),
        ("tar", "filter") => names.push("gzip"),
        ("split", "filter" | "verbose-filter") => names.push("cat"),
        ("zcmp", _) => names.push("cmp"),
        ("zdiff", _) => names.push("diff"),
        ("zstdless", _) => names.extend(["less", "zstd"]),
        ("zstdgrep" | "zgrep" | "zegrep" | "zfgrep", _) | ("zmore", "pager") => names.push("grep"),
        ("zless", _) => names.extend(["less", "gzip"]),
        ("zmore", _) => names.push("more"),
        ("man", "pager") => names.push("head"),
        ("flock", "wait") => names.extend(["echo", "sleep"]),
        ("vi", "filter-lines") | ("ex", "filter") => names.push("tr"),
        ("watch", "change" | "diff") => names.push("touch"),
        ("watch", "key-interrupt" | "key-quit" | "key-suspend" | "key-terminate") => {
            names.push("cat")
        }
        _ => (),
    }
    names
}

fn path_shell(program: &str, case: &Case) -> bool {
    matches!(program, "timeout" | "nohup") && case.argv.iter().any(|a| a == "sh")
        || matches!(
            (program, case.id.as_str()),
            ("vi", "filter-lines") | ("ex", "filter")
        )
}

fn shell(program: &str, case: &Case) -> bool {
    recorder_shell(program, case)
        || path_shell(program, case)
        || match program {
            "tar" => matches!(
                case.id.as_str(),
                "filter"
                    | "command"
                    | "command-bytes"
                    | "volume-script"
                    | "volume-info"
                    | "volume-stop"
                    | "child-ignore"
                    | "child-reset"
                    | "action-exec"
                    | "check-link"
                    | "sparse"
            ),
            "dc" | "ed" | "gawk" => case.id == "shell",
            "top" => case.id == "inspect-shell",
            "run-parts" => case.id == "report",
            "cron" | "crond" => case.id == "startup",
            "crontab" => case.id == "edit",
            "anacron" => matches!(case.id.as_str(), "run" | "serial"),
            "sed" => matches!(case.id.as_str(), "mode" | "permissions" | "shell"),
            "split" => case
                .argv
                .iter()
                .any(|a| a.as_bytes().starts_with(b"--filter=")),
            "zless" | "zstdless" => true,
            // The fixture editors are shell scripts.
            "vipw" | "vigr" => true,
            "env" | "xargs" => case.argv.iter().any(|a| a == "/bin/sh"),
            "less" => {
                case.env.contains_key("LESSOPEN")
                    && !case.env.contains_key("LESSSECURE")
                    && !case.argv.iter().any(|a| a == "-L")
            }
            "flock" => case.argv.iter().any(|a| a == "-c"),
            "watch" => !matches!(case.id.as_str(), "direct" | "invalid"),
            _ => false,
        }
}

fn private_target(program: &str, case: &Case) -> bool {
    if program == "renice" {
        return case.argv == ["-n", "4", "-p", "{pid}"]
            || case.argv == ["--relative", "2", "{peer_pid}"];
    }
    if program != "kill" {
        return false;
    }
    let args: Vec<_> = case.argv.iter().map(|a| a.as_bytes()).collect();
    matches!(
        args.as_slice(),
        [b"-s", b"0", b"{pid}"] | [b"-9", b"{pid}"] | [b"{pid}", b"-KILL"] | [b"-sKILL", b"{pid}"]
    )
}

/// The shadow and adduser tools, whose suites work on an account tree under
/// `-P`/`--prefix` or `-R`/`--root` (gpasswd: `-Q`).
const ACCOUNT_TOOLS: &[&str] = &[
    "passwd", "chpasswd", "useradd", "usermod", "userdel", "groupadd", "groupmod", "groupdel",
    "gpasswd", "chage", "chfn", "chsh", "grpck", "pwck", "vipw", "vigr", "adduser", "deluser",
    "addgroup", "delgroup",
];

// A suite's hosts.tsv gives the reason. The checks below also keep a case
// that needs the guest from running when its suite has no declaration.
fn unsupported(program: &str, case: &Case, variant: &variants::Variant<'_>) -> Option<Reason> {
    if variant.unsupported.is_some() {
        return variant.unsupported;
    }
    if matches!(program, "adjtimex" | "hwclock") {
        return Some(Reason::Clock);
    }
    if case.env.contains_key("BTEST_KEYBOARD") {
        return Some(Reason::Keyboard);
    }
    if case.env.contains_key("BTEST_CONSOLE") || case.env.contains_key("BTEST_VT") {
        return Some(Reason::Console);
    }
    if case.env.contains_key("BTEST_ROOT") && !variant.unprivileged {
        return Some(Reason::Privileged);
    }
    let selector = case.env.contains_key("BTEST_PROCESS") && selectors::allowed(program, case);
    for key in case.env.keys() {
        if selector
            && matches!(
                key.as_str(),
                "BTEST_PROCESS" | "BTEST_EXIT_ON" | "BTEST_STDOUT_LINES"
            )
            || key == "BTEST_PROCESS" && private_target(program, case)
            || variant.unprivileged
                && matches!(
                    key.as_str(),
                    "BTEST_ROOT" | "BTEST_HOST_INITIAL" | "BTEST_UNPRIVILEGED"
                )
        {
            continue;
        }
        if key.starts_with("BTEST_") && !matches!(key.as_str(), "BTEST_TERMINAL" | "BTEST_TIME") {
            return Some(Reason::MissingFacility);
        }
    }
    if identity(program)
        && program != "logname"
        && case.argv.is_empty()
        && variant.account.is_none()
        || !selector
            && matches!(program, "whoami" | "groups" | "id" | "pgrep" | "killall")
            && case.argv.iter().any(|s| s == "btest")
    {
        return Some(Reason::MissingFacility);
    }
    // resize consults the shell name for syntax only. Its sandbox keeps
    // the ordinary command profile, without the recorder's exec grant.
    let environment = case.env.iter().filter_map(|(key, value)| {
        let shell = key == "SHELL"
            && value == "/bin/sh"
            && matches!(program, "script" | "scriptlive" | "resize");
        // which checks executable metadata without launching the result.
        let lookup = program == "which" && key == "PATH" && value == ".:/bin";
        (!shell && !lookup).then_some(value)
    });
    let args = case.argv.iter().filter(|arg| {
        // mktemp rejects an absolute template with --tmpdir before creation.
        if program == "mktemp"
            && case.id == "absolute"
            && case.argv == ["--tmpdir=d", "/tmp/abcXXX"]
        {
            return false;
        }
        #[cfg(target_os = "linux")]
        if matches!(
            (program, case.id.as_str(), arg.as_bytes()),
            ("find", "selfstatus", b"/proc/self/status")
                | ("find", "proc-status", b"/proc")
                | ("stat", "procfs", b"/proc")
                | (
                    "ls",
                    "proc-self-fd" | "fd-color" | "fd-classify" | "fd-recursive",
                    b"/proc/self/fd"
                )
        ) {
            return false;
        }
        !(matches!(program, "env" | "xargs" | "which" | "start-stop-daemon") && *arg == "/bin/sh"
            || program == "flock" && *arg == "/proc/self/exe")
    });
    // An account tool given a root directory reads its path arguments (homes,
    // shells, skeletons) inside that tree, not on the host.
    let rooted = ACCOUNT_TOOLS.contains(&program)
        && case.argv.iter().any(|a| {
            let a = a.as_bytes();
            matches!(a, b"-P" | b"-R" | b"-Q" | b"--prefix" | b"--root")
                || a.starts_with(b"--prefix=")
                || a.starts_with(b"--root=")
        });
    let args = args.filter(|_| !rooted);
    for arg in args.chain(environment) {
        let bytes = arg.as_bytes();
        for value in bytes.split(|&b| b == b'=' || b == b':') {
            let at =
                |p: &[u8]| value == p || value.strip_prefix(p).is_some_and(|v| v.starts_with(b"/"));
            if at(b"/dev/console") || at(b"/dev/tty0") {
                return Some(Reason::Console);
            }
            if [
                b"/var".as_slice(),
                b"/run",
                b"/root",
                b"/opt/breenix",
                b"/home",
                b"/proc",
                b"/sys",
                b"/etc",
                b"/bin",
                b"/usr",
                b"/tmp",
            ]
            .into_iter()
            .any(at)
            {
                return Some(Reason::MissingFacility);
            }
        }
    }
    None
}

#[test]
fn fixture_reasons() {
    let suite = Suite::parse(r#"{"format":1,"program":"hwclock","binary":"hwclock","cases":[{"id":"clock","source":"manual","argv":[],"env":{"BTEST_ROOT":"1"}}]}"#).unwrap();
    assert_eq!(
        unsupported("hwclock", &suite.cases[0], &Default::default())
            .unwrap()
            .as_str(),
        "clock"
    );
}

/// A privileged suite's BTEST_UNPRIVILEGED case runs as an ordinary account
/// on the guest, so an unprivileged host declared in hosts.tsv runs it too.
#[test]
fn unprivileged_case_of_a_privileged_suite() {
    let suite = Suite::parse(r#"{"format":1,"program":"su","binary":"su","cases":[{"id":"caller","source":"manual","argv":[],"env":{"BTEST_ROOT":"1","BTEST_UNPRIVILEGED":"1"}}]}"#).unwrap();
    let mut variant = variants::Variant::default();
    assert_eq!(
        unsupported("su", &suite.cases[0], &variant).unwrap().as_str(),
        "privileged"
    );
    variant.unprivileged = true;
    assert_eq!(unsupported("su", &suite.cases[0], &variant), None);
}

#[test]
fn replay_resize_shell_is_data_only() {
    let mut suite =
        Suite::parse(include_str!("../../../userland/resize/suite/manifest.json")).unwrap();
    let case = &mut suite.cases[0];
    assert_eq!(unsupported("resize", case, &Default::default()), None);
    assert!(!recorder_shell("resize", case));
    case.env.insert("SHELL".into(), "/bin/other".into());
    assert!(unsupported("resize", case, &Default::default()).is_some());
    case.env.insert("SHELL".into(), "/bin/sh".into());
    case.argv.push("/bin/sh".into());
    assert!(unsupported("resize", case, &Default::default()).is_some());
}

#[test]
fn recorder_shell_fixture() {
    let mut suite = Suite::parse(r#"{"format":1,"program":"script","binary":"script","cases":[{"id":"shell","source":"gnu","argv":[],"env":{"SHELL":"/bin/sh"}}]}"#).unwrap();
    let case = &mut suite.cases[0];
    assert_eq!(unsupported("script", case, &Default::default()), None);
    assert!(unsupported("other", case, &Default::default()).is_some());
    case.argv.push("/bin/sh".into());
    assert!(unsupported("script", case, &Default::default()).is_some());
    case.argv.clear();
    case.env.insert("SHELL".into(), "/bin/other".into());
    assert!(unsupported("script", case, &Default::default()).is_some());
}

// POSIX exec keeps ignored signals ignored and the signal mask in place.
// Under nohup or a background shell, a case would inherit both and survive
// the signal it expects. The captures started with default actions.
fn command(
    binary: &Path,
    dir: &Path,
    case: &Case,
    program: &str,
    slave: Option<&File>,
) -> io::Result<Command> {
    let mut cmd = host::command(binary, dir, case, program, slave)?;
    let signals = bu_sys::screen::signal_mask().op("list signals")?;
    // FreeBSD signal(3) assigns 32 to SIGTHR, which sigaction rejects.
    #[cfg(target_os = "freebsd")]
    let signals = signals & !signal::sigmask(32);
    // SAFETY: only signal system calls and stack storage before exec.
    unsafe {
        cmd.pre_exec(move || {
            for n in 1..=64 {
                if signals & signal::sigmask(n) != 0
                    && !matches!(n, signal::SIGKILL | signal::SIGSTOP)
                {
                    signal::sigaction(n, Some(&signal::Sigaction::default_action()), None)?;
                }
            }
            signal::SignalSet::default().restore()
        });
    }
    Ok(cmd)
}

// A private cat blocks on our pipe in its own restricted session. Its PID
// stays reserved until we reap it, even if the command sends SIGKILL.
struct Target {
    child: Child,
    signal: Option<i32>,
}

impl Target {
    fn start(binary: &Path, dir: &Path, case: &Case) -> Result<Option<Self>> {
        let Some(mode) = case.env.get("BTEST_PROCESS") else {
            return Ok(None);
        };
        let signal = match mode.as_bytes() {
            b"alive" => None,
            b"9" => Some(9),
            _ => return Err("invalid process fixture".into()),
        };
        let child = command(&binary.with_file_name("cat"), dir, case, "cat", None)
            .op("prepare process fixture")?
            .current_dir(dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .op("spawn process fixture")?;
        Ok(Some(Self { child, signal }))
    }

    fn finish(mut self) -> Result<()> {
        if self.signal.is_none() && self.child.try_wait().op("poll process fixture")?.is_some() {
            return Err("process fixture exited before the probe completed".into());
        }
        // wait closes stdin. An unsignalled cat exits normally on EOF,
        // so a missed signal fails without a timeout or cleanup signal.
        let status = self.child.wait().op("reap process fixture")?;
        if self
            .signal
            .map_or(!status.success(), |s| status.signal() != Some(s))
        {
            return Err(format!("unexpected process fixture status: {status}").into());
        }
        Ok(())
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn run_case(
    suite: &Path,
    program: &str,
    binary: &Path,
    budget: &Scratch<'_>,
    case: &Case,
    variant: variants::Variant<'_>,
    deadline: Instant,
) -> Result<Outcome> {
    let start = Instant::now();
    if start >= deadline {
        return Err("case or suite timed out before setup".into());
    }
    let dir = budget.dir;
    let mut goldens = variant
        .goldens(suite, case)
        .map_err(|e| format!("load goldens: {e}"))?;
    if matches!(program, "ping" | "traceroute") && case.id == "gateway" {
        compare::gateway(&mut goldens.out, std::net::Ipv4Addr::LOCALHOST);
    }
    DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .op("create case directory")?;
    if let Some(name) = &case.fixture {
        let spec = fs::read_to_string(suite.join("fixtures").join(format!("{name}.json")))
            .op("read fixture")?;
        let fixture = Fixture::parse(&spec)?;
        // Each host applies the process mask to symlinks. The single-threaded
        // runner stages fixtures in a private directory with explicit modes.
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let mask = bu_sys::replace_umask(0);
        let result = fixture.materialize(dir);
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        bu_sys::replace_umask(mask);
        if let Err(e) = result {
            if e.kind() == io::ErrorKind::InvalidFilename || host::invalid_name(&e) {
                return variant.refused_name();
            }
            return Err(format!("fixture {name}: {e}").into());
        }
    }
    #[cfg(target_os = "macos")]
    if program == "tar" && case.id == "mapped" {
        // The capture maps the fixture owner's IDs, which vary by host.
        use std::os::unix::fs::MetadataExt;
        let member = fs::metadata(dir.join("member")).op("stat tar member")?;
        for (map, id, dest) in [
            ("u", member.uid(), "archive:41"),
            ("g", member.gid(), "staff:42"),
        ] {
            let path = dir.join(map);
            let key = format!("+{id} ");
            if !fs::read_to_string(&path)
                .op("read tar ID map")?
                .lines()
                .any(|line| line.starts_with(&key))
            {
                writeln!(
                    fs::OpenOptions::new()
                        .append(true)
                        .open(path)
                        .op("open tar ID map")?,
                    "{key}{dest}"
                )
                .op("write tar ID map")?;
            }
        }
    }
    if !variant.names_supported(dir)? {
        return variant.refused_name();
    }
    let input = suite.join("inputs").join(format!("{}.in", case.input_id()));
    let command_start = Instant::now();
    // The command's sandbox can name the terminal, so open it first.
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let terminal = match case.script {
        Some(_) => Some(host::pair(false).op("open PTY")?),
        None => None,
    };
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let slave = terminal.as_ref().map(|(_, slave)| slave);
    #[cfg(target_os = "linux")]
    let slave = None;
    // Open the worker image before entering the case's Landlock domain.
    let image = (case.env.contains_key("BTEST_PROCESS") && selectors::allowed(program, case))
        .then(|| File::open(env::current_exe()?))
        .transpose()?;
    let mut cmd = command(binary, dir, case, program, slave).op("prepare case command")?;
    let io_start = Instant::now();
    cmd.current_dir(dir).env_clear();
    // Spill files belong under the case's write policy and scratch budget.
    // env prints its inherited environment, which has no TMPDIR in capture.
    if program != "env" {
        cmd.env("TMPDIR", dir);
    }
    // This PAX fixture streams to stdout and serializes the capture's
    // /tmp in the header. On macOS, temp_dir() without TMPDIR selects
    // a per-account directory instead.
    if program == "tar" && case.id == "volume" {
        #[cfg(target_os = "macos")]
        cmd.env("TMPDIR", "/tmp");
        #[cfg(not(target_os = "macos"))]
        cmd.env_remove("TMPDIR");
    }
    // Let which use its documented default search path when PATH is absent.
    if program != "which" {
        cmd.env("PATH", binary.parent().unwrap());
    }
    cmd.env("HOME", dir)
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .envs(case.env.iter().filter(|(k, _)| !k.starts_with("BTEST_")))
        .stderr(Stdio::piped());
    let raw = case.env.contains_key("BTEST_TERMINAL");
    if raw {
        if matches!(case.stdout, Stdout::Closed) {
            return Err("terminal requires open stdout".into());
        }
        cmd.env("TERM", "xterm");
    }
    let mut bytes = None;
    if let Some(fuzz) = &case.fuzz {
        let path = dir.join(".btest-input");
        let mut file = File::create_new(&path).op("create scratch file")?;
        fs::remove_file(path).op("unlink scratch file")?;
        file.write_all(&fuzz.input(&input)?)
            .op("write fuzz input")?;
        file.rewind().op("rewind scratch file")?;
        cmd.stdin(file)
            .env("BTEST_STEP_LIMIT", fuzz.steps.to_string());
    } else if raw || case.script.is_some() {
        if input.try_exists().op("stat case input")? {
            bytes = Some(fs::read(input).op("read case input")?);
        }
    } else if input.try_exists().op("stat case input")? {
        cmd.stdin(File::open(input).op("open case input")?);
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(match case.stdout {
        Stdout::Closed => unwritable_stdout().op("prepare closed stdout")?,
        _ => Stdio::piped(),
    });
    // FreeBSD flock(2) needs a lockable descriptor. Preserve the
    // stdout comparison by capturing the bytes in an unlinked file.
    #[cfg(target_os = "freebsd")]
    let descriptor = if program == "flock" && case.id == "descriptor" {
        let path = dir.join(".stdout");
        let file = File::create_new(&path).op("create scratch file")?;
        fs::remove_file(path).op("unlink scratch file")?;
        cmd.stdout(file.try_clone().op("duplicate flock stdout")?);
        Some(file)
    } else {
        None
    };
    budget.check()?;
    let mut tree = None;
    let mut login = Vec::new();
    let mut target = None;
    if let Some(image) = image {
        let workers =
            process_fixture::Tree::start(case, dir, image).op("start selector workers")?;
        login = selectors::localize(program, case, &mut goldens)?;
        goldens.out = workers.expand(&goldens.out);
        goldens.err = workers.expand(&goldens.err);
        tree = Some(workers);
    } else {
        target = Target::start(binary, dir, case)?;
    }
    let mut absolute = None;
    if program == "renice" && goldens.status == "0" {
        // The target is one child, or the 0 that setpriority(2) reads as the
        // caller's own group or user. Translate the baseline of 0 before
        // launch, keeping the relative operand and absolute semantics.
        let relative = case.argv[0] == "--relative";
        let delta: i32 = case.argv[1].to_str().ok_or("invalid priority")?.parse()?;
        let token = case.argv.last().and_then(|a| a.to_str()).unwrap();
        let (id, kind) = match &target {
            Some(target) => (target.child.id().to_string(), "process ID"),
            None if case.argv[2] == "-g" => ("0".into(), "process group ID"),
            None => ("0".into(), "user ID"),
        };
        let line = |id: &str, old, new| {
            format!("{id} ({kind}) old priority {old}, new priority {new}\n").into_bytes()
        };
        if goldens.out != line(token, 0, delta) {
            return Err("unexpected renice capture".into());
        }
        let (old, maximum) = host::priority().op("getpriority")?;
        let new = (old + delta).min(maximum);
        // The login session can have a lower nice value than the runner, and
        // getpriority(2) reports the lowest in the account.
        let shown = if kind == "user ID" {
            process::getpriority(process::Scope::User, 0).op("getpriority")?
        } else {
            old
        };
        goldens.out = line(&id, shown, new);
        if !relative {
            absolute = Some(new.to_string());
        }
    }
    for (index, arg) in variant.args(case).iter().enumerate() {
        if let Some(value) = absolute.as_ref().filter(|_| index == 1) {
            cmd.arg(value);
        } else if let Some(workers) = &tree {
            if arg == "btest" {
                cmd.arg(OsString::from_vec(login.clone()));
            } else {
                cmd.arg(OsString::from_vec(workers.expand(arg.as_bytes())));
            }
        } else if let Some(target) = target
            .as_ref()
            .filter(|_| arg == "{pid}" || arg == "{peer_pid}")
        {
            cmd.arg(target.child.id().to_string());
        } else if cfg!(any(target_os = "macos", target_os = "freebsd"))
            && program == "flock"
            && arg == "/proc/self/exe"
        {
            cmd.arg(binary);
        } else {
            cmd.arg(arg);
        }
    }
    let now = Instant::now();
    if now >= deadline {
        return Err(format!(
            "case or suite timed out before spawn (fixtures {:?}, command {:?}, and I/O {:?})",
            command_start - start,
            io_start - command_start,
            now - io_start
        )
        .into());
    }
    let client = daemon::Client::prepare(&mut cmd, program, &case.id)?;
    let peer = peer::Peer::start(program, &case.id)?;
    let prefix = variant.prefix(case, &goldens.out);
    #[cfg(target_os = "linux")]
    let result = if let Some(script) = &case.script {
        terminal::run(&mut cmd, script, deadline, bytes.as_deref()).op("run Linux PTY script")?
    } else {
        capture::run(
            cmd,
            case,
            (prefix, bytes.as_deref()),
            deadline,
            budget,
            tree.as_mut(),
        )?
    };
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let result = capture::run(
        cmd,
        terminal,
        case,
        (prefix, bytes.as_deref()),
        deadline,
        budget,
        tree.as_mut(),
    )?;
    client.finish()?;
    peer.finish()?;
    if let Some(workers) = tree {
        if program == "snice" && case.id == "change" {
            workers.check_nice(18)?;
        }
        workers.finish()?;
    }
    if let Some(target) = target {
        target.finish()?;
    }
    budget.check()?;
    let (status, out, err) = result;
    #[cfg(target_os = "freebsd")]
    let out = if let Some(mut file) = descriptor {
        use std::io::Read;
        file.rewind().op("rewind scratch file")?;
        let mut bytes = Vec::new();
        file.take(bu_case::MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut bytes)
            .op("read flock stdout")?;
        if bytes.len() > bu_case::MAX_OUTPUT {
            return Err("stdout limit exceeded".into());
        }
        bytes
    } else {
        out
    };
    let diff = compare::check(case, binary, dir, goldens, status, &out, &err)?;
    if Instant::now() >= deadline {
        return Err("case or suite timed out".into());
    }
    Ok(diff.map_or(Outcome::Pass, Outcome::Fail))
}

fn stage(program: &str, binary: &Path, exe: &Path) -> Result<()> {
    // Copy without inheriting set-id bits. Check the bytes we will run.
    let mut input = File::open(binary).map_err(|e| format!("open {program} executable: {e}"))?;
    let mut output = File::create_new(exe).op("create staged executable")?;
    io::copy(&mut input, &mut output).op("copy executable")?;
    output
        .set_permissions(fs::Permissions::from_mode(0o555))
        .op("chmod staged executable")?;
    drop(output);
    #[cfg(cross_freebsd)]
    host::verify(program, exe).op("verify staged executable")?;
    #[cfg(any(target_os = "macos", all(target_os = "freebsd", not(cross_freebsd))))]
    if !std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/host_safety.py"
        ))
        .arg("replay")
        .arg(program)
        .arg(exe)
        .arg(binary)
        .status()
        .op("run host safety guard")?
        .success()
    {
        return Err("native host safety check failed".into());
    }
    Ok(())
}

// renice -u reaches the account's other processes that the caller can see.
// Run it only where the host shows that the suite has the account to itself.
fn shared_account(
    program: &str,
    case: &Case,
    private: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    Ok(program == "renice" && case.argv.iter().any(|a| a == "-u" || a == "--user") && !private()?)
}

fn root_suite(suite: &Suite, package: Option<&str>) -> Result<()> {
    if suite.program != "chroot"
        || suite.binary != "chroot"
        || !matches!(package, None | Some("chroot" | "bu"))
        || !suite
            .cases
            .iter()
            .all(|case| case.env.get("BTEST_ROOT").is_some_and(|v| v == "1"))
    {
        return Err("root requires the chroot suite with BTEST_ROOT=1 on each case".into());
    }
    Ok(())
}

#[test]
fn root_gate_suite() {
    let mut suite =
        Suite::parse(include_str!("../../../userland/chroot/suite/manifest.json")).unwrap();
    assert!(root_suite(&suite, None).is_ok());
    suite.program = "renice".into();
    assert!(root_suite(&suite, None).is_err());
    suite.program = "chroot".into();
    suite.cases[0].env.remove("BTEST_ROOT");
    assert!(root_suite(&suite, None).is_err());
}

#[test]
fn root_gate_artifact() {
    let mut suite =
        Suite::parse(include_str!("../../../userland/chroot/suite/manifest.json")).unwrap();
    assert!(root_suite(&suite, Some("bu")).is_ok());
    assert!(root_suite(&suite, Some("renice")).is_err());
    suite.binary = "renice".into();
    assert!(root_suite(&suite, Some("bu")).is_err());
}

fn replay(
    rooted: bool,
    path: &Path,
    suite: Suite,
    package: Option<&str>,
    binary: &Path,
    root: &Path,
    aliases: impl Iterator<Item = OsString>,
) -> Result<(Json, bool)> {
    let mut variants = variants::load(path, &suite)?;
    let answered = variants::answered(&suite, &variants);
    let bin = root.join("bin");
    fs::create_dir(&bin).op("create staging directory")?;
    let exe = bin.join(&suite.binary);
    if let Some(package) = package {
        // Keep the artifact outside PATH. The suite runs through an actual
        // command link, even when canonicalization resolved a symlink to bu.
        let artifact = root.join(".artifact");
        stage(package, binary, &artifact)?;
        fs::hard_link(artifact, &exe).op("link suite binary")?;
    } else {
        stage(&suite.program, binary, &exe)?;
    }
    let mut siblings = std::collections::BTreeSet::new();
    let mut sh = false;
    for case in &suite.cases {
        siblings.extend(helpers(&suite.program, case));
        if private_target(&suite.program, case) && case.env.contains_key("BTEST_PROCESS") {
            siblings.insert("cat");
        }
        sh |= path_shell(&suite.program, case);
    }
    for name in siblings {
        if package == Some("bu") {
            // Give only the helpers this suite requested the verified bytes.
            fs::hard_link(&exe, bin.join(name)).op("link bu helper")?;
        } else {
            stage(name, &binary.with_file_name(name), &bin.join(name))?;
        }
    }
    if sh {
        symlink("/bin/sh", bin.join("sh")).op("link shell")?;
    }
    for alias in aliases {
        if Path::new(&alias).file_name() != Some(alias.as_os_str())
            || alias.as_bytes().contains(&b':')
        {
            return Err("alias must be a file name".into());
        }
        if alias != suite.binary.as_str() {
            fs::hard_link(&exe, bin.join(alias)).op("link alias")?;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut remaining = SCRATCH_LIMIT;
    let mut passed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut refused_names = 0;
    let mut missing_facilities = 0;
    let mut records = Vec::new();
    let mut passed_ids = std::collections::BTreeSet::new();
    for case in &suite.cases {
        let dir = root.join(format!("case-{}", case.id));
        let budget = Scratch {
            dir: &dir,
            allowance: remaining,
            remaining: remaining.into(),
        };
        let variant = variants.remove(case.id.as_str()).unwrap_or_default();
        let missing_on_host = variant.missing_on_host;
        let shared = shared_account(&suite.program, case, host::private_account)
            .op("list the account's processes")?;
        let reason = if shared {
            Some(Reason::Privileged)
        } else {
            unsupported(&suite.program, case, &variant)
                .filter(|reason| !(rooted && *reason == Reason::Privileged))
        };
        let run_one = |budget: &Scratch<'_>| match reason {
            Some(reason) => Outcome::Unsupported(reason),
            None => {
                let unprivileged = variant.unprivileged;
                let run = || {
                    run_case(
                        path,
                        &suite.program,
                        &exe,
                        budget,
                        case,
                        variant,
                        deadline.min(Instant::now() + case.timeout),
                    )
                };
                if unprivileged {
                    let node = || bu_sys::system_fields().map(|[_, node, ..]| node);
                    variants::keep_name(node, run)
                } else {
                    run()
                }
                .unwrap_or_else(|e| Outcome::Fail(e.to_string()))
            }
        };
        // Landlock restrictions last until thread exit. Keep the next
        // case and the suite's cleanup outside the worker domain.
        #[cfg(target_os = "linux")]
        let (mut outcome, budget) = if host::shared_domain(&suite.program, case) {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || (run_one(&budget), budget))
                    .join()
                    .unwrap()
            })
        } else {
            (run_one(&budget), budget)
        };
        #[cfg(not(target_os = "linux"))]
        let mut outcome = run_one(&budget);
        if let Err(e) = budget.check() {
            outcome = Outcome::Fail(e);
        }
        remaining = budget.remaining.get();
        if let Err(e) = remove_scratch(&dir) {
            outcome = Outcome::Fail(format!("cleanup: {e}"));
        }
        let (status, detail) = match outcome {
            Outcome::Pass => {
                passed_ids.insert(case.id.as_str());
                passed += 1;
                ("pass", Json::Null)
            }
            Outcome::Fail(reason) => {
                failed += 1;
                // Keep a bounded excerpt even for a megabyte-long diff line.
                let excerpt: String = reason.chars().take(4096).collect();
                ("fail", excerpt.into())
            }
            Outcome::Unsupported(reason) => {
                if missing_on_host && reason == Reason::MissingFacility {
                    missing_facilities += 1;
                }
                skipped += 1;
                ("unsupported", reason.as_str().into())
            }
            Outcome::RefusedName => {
                refused_names += 1;
                ("unsupported", Reason::MissingFacility.as_str().into())
            }
        };
        records.push(Json::object([
            ("id", case.id.clone().into()),
            ("status", status.into()),
            ("detail", detail),
        ]));
    }
    // A host declaration alone cannot complete a suite. Inferred skips
    // and shared-account restrictions still leave it incomplete.
    let ok = passed + refused_names > 0
        && passed + refused_names + missing_facilities == suite.cases.len();
    let options = options::Inventory::load(&suite.program)
        .map(|inventory| {
            inventory.record(
                path,
                &suite.program,
                &suite.cases,
                Some(&passed_ids),
                &answered,
            )
        })
        .transpose()?
        .unwrap_or(Json::Null);
    Ok((
        Json::object([
            ("program", suite.program.into()),
            ("host", env::consts::OS.into()),
            ("arch", env::consts::ARCH.into()),
            (
                "form",
                if package == Some("bu") {
                    "bu"
                } else {
                    "individual"
                }
                .into(),
            ),
            ("options", options),
            ("passed", Json::number(passed)),
            ("failed", Json::number(failed)),
            ("unsupported", Json::number(skipped + refused_names)),
            ("cases", Json::Array(records)),
        ]),
        ok,
    ))
}

fn unwritable_stdout() -> io::Result<Stdio> {
    // FreeBSD pipes are bidirectional. Use a read-only descriptor so
    // write(2) reports EBADF even when the other pipe end is gone.
    #[cfg(target_os = "freebsd")]
    return File::open("/dev/null").map(Stdio::from);
    #[cfg(not(target_os = "freebsd"))]
    Ok(Stdio::from(io::pipe()?.0))
}

fn run() -> Result<bool> {
    if env::args_os().skip(1).eq(["__fixture"]) {
        process_fixture::worker()?;
        return Ok(true);
    }
    let rooted = host::contained_root()?;
    let mut args = env::args_os().skip(1);
    const USAGE: &str = "Usage: breplay [--package NAME] BINARY SUITE NEW_WORK_ROOT [ALIAS ...]";
    let first = args.next().ok_or(USAGE)?;
    if first == "--option-map" {
        if rooted {
            return Err("option mapping requires an unprivileged account".into());
        }
        let mut next = args.next().ok_or(USAGE)?;
        // A host repository's own rows, for commands it builds and this
        // inventory leaves out, arrive on stdin.
        let extra: &'static str = if next == "--extra-rows" {
            use std::io::Read;
            next = args.next().ok_or(USAGE)?;
            let mut rows = String::new();
            std::io::stdin().read_to_string(&mut rows)?;
            rows.leak()
        } else {
            ""
        };
        let path = PathBuf::from(next);
        let system = args.next();
        if args.next().is_some() {
            return Err("expected a suite directory and an optional host".into());
        }
        let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json"))?)?;
        let inventory =
            options::Inventory::load_with(&suite.program, extra).ok_or("no option inventory")?;
        // Only a host run has host answers. The guest keeps the goldens.
        let answered = if system.is_some_and(|s| s != "breenix") {
            variants::answered(&suite, &variants::load(&path, &suite)?)
        } else {
            Default::default()
        };
        println!(
            "{}",
            inventory.record(&path, &suite.program, &suite.cases, None, &answered)?
        );
        return Ok(true);
    }
    let (package, binary) = if first == "--package" {
        let name = args
            .next()
            .and_then(|s| s.into_string().ok())
            .filter(|s| bu_case::package_name(s))
            .ok_or(USAGE)?;
        (Some(name), args.next().ok_or(USAGE)?)
    } else {
        (None, first)
    };
    let binary = PathBuf::from(binary);
    if rooted && binary == Path::new("__pty-job") {
        return Err("PTY supervision requires an unprivileged account".into());
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    if binary == Path::new("__pty-job") {
        job::supervise()?;
        return Ok(true);
    }
    #[cfg(target_os = "linux")]
    if binary == Path::new("__pty-job") {
        terminal::job(args).op("supervise Linux PTY job")?;
        return Ok(true);
    }
    let binary = binary.canonicalize().op("resolve executable path")?;
    if !binary.is_file() {
        return Err("expected a prebuilt executable".into());
    }
    let path = PathBuf::from(args.next().ok_or(USAGE)?)
        .canonicalize()
        .op("resolve suite path")?;
    let root = PathBuf::from(args.next().ok_or(USAGE)?);
    let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json")).op("read manifest")?)?;
    let oracle = path.join("golden/ORACLE");
    if oracle.try_exists().op("locate reference versions")? {
        let release = include_str!("../../../userland/COREUTILS-REFERENCE").trim();
        for row in fs::read_to_string(oracle)
            .op("read reference versions")?
            .lines()
        {
            let version = row.rsplit('\t').next().unwrap_or_default();
            if version.contains("coreutils")
                && version
                    .strip_prefix("coreutils ")
                    .and_then(|v| v.split('-').next())
                    != Some(release)
            {
                return Err(format!(
                    "expected coreutils {release}, recapture with bcapture --linux: {row}"
                )
                .into());
            }
        }
    }
    if rooted {
        root_suite(&suite, package.as_deref())?;
    }
    DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .op("create work root")?;
    let result = root
        .canonicalize()
        .op("resolve work root")
        .map_err(Into::into)
        .and_then(|dir| {
            replay(
                rooted,
                &path,
                suite,
                package.as_deref(),
                &binary,
                &dir,
                args,
            )
        });
    remove_scratch(&root).op("remove work root")?;
    let (record, ok) = result?;
    println!("{record}");
    Ok(ok)
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("breplay: {e}");
            ExitCode::from(2)
        }
    }
}
