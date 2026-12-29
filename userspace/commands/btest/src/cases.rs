use crate::accounts::{self, Caller};
use crate::fixture;
use crate::leftovers::{self, Leftovers};
use bu_case::{json::Json, Case, Fixture, Goldens, Stdout, MAX_OUTPUT};
use bu_harness::process_fixture::Tree;
use bu_sys::Entry;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::os::unix::fs::{fchown, DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use std::{ffi::OsString, io::Write, os::fd::OwnedFd, os::unix::ffi::OsStringExt};

#[path = "h2.rs"]
mod h2;
#[path = "mount_fixture.rs"]
mod mount_fixture;
use bu_harness::scratch::{remove_scratch, Scratch, SCRATCH_LIMIT};
use bu_harness::{compare, daemon};

const WORK: &str = "/var/lib/btest/work";

/// Whether the record is of a refusal of one of these processes: the program under test, or
/// the login that telnetd starts.
fn is_refusal(record: &bu_utmp::Record, program: &str, family: &[u32]) -> bool {
    // ftpd names its process, as in ftp1962, and the client by its name in /etc/hosts.
    let line: &[u8] = if program == "ftpd" { b"ftp" } else { b"pts/" };
    let hosts = [&b"localhost"[..], b"127.0.0.1"];
    record.kind == bu_utmp::LOGIN
        && family.iter().any(|&pid| record.pid as u32 == pid)
        && record.line.starts_with(line)
        && hosts.contains(&&record.host[..])
}

fn verify_refusal(program: &str, offset: u64, family: &[u32]) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(bu_utmp::FAILED)?;
    let layout = bu_utmp::Layout::for_file(&mut file)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0; layout.size()];
    // Another refusal can come between. The file ends after a few records, as a rule.
    for _ in 0..16 {
        match file.read_exact(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            read => read?,
        }
        if is_refusal(&bu_utmp::Record::decode(&buf, layout), program, family) {
            return Ok(());
        }
    }
    Err(io::Error::other("no new loopback refusal of this program"))
}

#[test]
fn a_refusal_of_another_process_does_not_count() {
    let record = |pid, line: &[u8]| bu_utmp::Record {
        kind: bu_utmp::LOGIN,
        pid,
        line: line.into(),
        host: b"localhost".into(),
        ..Default::default()
    };
    assert!(is_refusal(&record(7, b"ftp7"), "ftpd", &[7]));
    assert!(!is_refusal(&record(8, b"ftp8"), "ftpd", &[7]));
    // telnetd is 7, and its login is 9.
    assert!(is_refusal(&record(9, b"pts/1"), "telnetd", &[7, 9]));
    assert!(!is_refusal(&record(8, b"pts/2"), "telnetd", &[7, 9]));
    assert!(!is_refusal(&record(9, b"tty1"), "telnetd", &[7, 9]));
}

const RESOURCE_CAPS: [(bu_sys::Resource, u64); 4] = [
    (bu_sys::Resource::CpuSeconds, 2),
    (bu_sys::Resource::FileSize, 16 * 1024 * 1024),
    (bu_sys::Resource::ProcessCount, 16),
    (bu_sys::Resource::AddressSpace, 64 * 1024 * 1024),
];

pub fn supervisor(stage: &Path, id: &str, json: bool, command: &[String]) -> Result<Json, String> {
    let (uid, gid) = fs::read_to_string("/etc/passwd")
        .map_err(|e| format!("/etc/passwd: {e}"))?
        .lines()
        .filter_map(|line| line.strip_prefix("btest:"))
        .find_map(|line| {
            let mut ids = line.split(':').skip(1).map(|n| n.parse::<u32>().ok());
            Some((ids.next()??, ids.next()??))
        })
        .filter(|&(uid, gid)| uid != 0 && gid != 0)
        .ok_or("no unprivileged btest account")?;

    let suite_dir = stage.join("suite");
    let suite = super::load_suite(&suite_dir)?;
    let privileged = fixture::privileged(&suite)?;
    let callers = suite
        .cases
        .iter()
        .map(|case| {
            accounts::caller(case, privileged, (uid, gid)).map_err(|e| format!("{}: {e}", case.id))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let expected = if privileged { 0 } else { uid };
    if bu_sys::user_ids() != (expected, expected) {
        return Err("wrong supervisor credentials".into());
    }
    let clock = crate::clock::Clock::start(&suite, privileged)
        .map_err(|e| format!("clock fixture: {e}"))?;
    let root = Path::new(if privileged { super::STATE } else { WORK })
        .join(id)
        .with_extension(&suite.program);
    DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .map_err(|e| format!("{}: {e}", root.display()))?;
    let left = Leftovers(root.clone());
    // The btest account passes through to the directories of its own cases.
    if callers
        .iter()
        .any(|c| matches!(c, Caller::Unprivileged(..)))
    {
        fs::set_permissions(&root, fs::Permissions::from_mode(0o711))
            .map_err(|e| format!("{}: {e}", root.display()))?;
    }
    let binary = stage.join("bin").join(&suite.binary);
    let itself = fs::read_link(stage.join(super::ITSELF));
    // No case has this name: an ID has no dot.
    let programs = root.join(".programs");
    let mut programs_size = 0;
    if callers.contains(&Caller::Accounts) {
        programs_size = accounts::copy_programs(&programs, &binary, Path::new("/bin/sh"))
            .map_err(|e| format!("account programs: {e}"))?;
    }
    // One case that waits, as for cron's next minute, does not take the others' time.
    let half = Duration::from_secs(30);
    let waits = suite.cases.iter().map(|case| case.timeout).filter(|timeout| *timeout > half).max();
    let deadline = Instant::now() + 2 * half + waits.unwrap_or_default();
    let lacking = fs::read_to_string(suite_dir.join(super::LACKING))
        .map_err(|e| format!("{}: {e}", super::LACKING))?;
    let mut failed = 0;
    let mut unsupported = 0;
    let mut cases = Vec::new();
    let mut stream_error = None;
    let mut remaining = SCRATCH_LIMIT;
    for (case, caller) in suite.cases.iter().zip(&callers) {
        let start = Instant::now();
        let mut rows = lacking.lines().filter_map(|line| line.split_once('\t'));
        let lacks = rows.find(|(id, _)| *id == case.id).map(|(_, word)| word);
        let scratch = root.join(&case.id);
        // The linked programs are not the case's own data.
        let linked = match caller {
            Caller::Accounts => programs_size,
            _ => 0,
        };
        let budget = Scratch {
            dir: &scratch,
            allowance: remaining + linked,
            remaining: remaining.into(),
        };
        let run = || {
            let binary = match &itself {
                Ok(itself) if case.env.contains_key(accounts::INSTALLED) => itself,
                _ => &binary,
            };
            run_case(
                &suite_dir,
                binary,
                &programs,
                &budget,
                deadline,
                (case, caller),
                clock.as_ref(),
                command,
            )
        };
        let comparison = match &clock {
            _ if lacks.is_some() => Ok(None),
            Some(clock) => clock
                .run(case, run)
                .unwrap_or_else(|e| Err(format!("clock fixture: {e}"))),
            // dnsdomainname is hostname -d and takes the same fixture.
            None if matches!(suite.program.as_str(), "hostname" | "dnsdomainname")
                && privileged =>
            {
                fixture::hostname(case, run)
                    .map_err(|e| format!("hostname fixture: {e}"))
                    .and_then(|r| r)
            }
            None => run(),
        };
        leftovers::end(&scratch);
        let comparison = budget.check().and(comparison);
        remaining = budget.remaining.get();
        let cleanup = remove_scratch(&scratch);
        let (status, key, diagnostic) = match (lacks, comparison, cleanup) {
            (Some(word), ..) => ("unsupported", "reason", word.into()),
            (_, Ok(None), Ok(())) => ("pass", "", Json::Null),
            (_, Ok(Some(diff)), Ok(())) => ("fail", "diff", diff.into()),
            (_, Err(error), _) => ("error", "error", error.into()),
            (_, _, Err(error)) => ("error", "error", format!("scratch cleanup: {error}").into()),
        };
        failed += usize::from(matches!(status, "fail" | "error"));
        unsupported += usize::from(status == "unsupported");
        let mut entry = vec![
            ("id".into(), case.id.clone().into()),
            ("status".into(), status.into()),
            ("ms".into(), Json::number(start.elapsed().as_millis())),
        ];
        if status != "pass" {
            entry.push((key.into(), diagnostic));
        }
        let mut fields: std::collections::BTreeMap<_, _> = entry.into_iter().collect();
        if json && stream_error.is_none() {
            fields.insert("kind".into(), "case".into());
            fields.insert("pkg".into(), suite.program.clone().into());
            let event = Json::Object(fields);
            stream_error = super::write_case_line(&event.to_string()).err();
            let Json::Object(result) = event else {
                unreachable!();
            };
            fields = result;
            fields.remove("kind");
            fields.remove("pkg");
        }
        cases.push(Json::Object(fields));
    }
    drop(left);
    remove_scratch(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    if let Some(error) = stream_error {
        return Err(error);
    }
    Ok(Json::object([
        ("passed", Json::number(cases.len() - failed - unsupported)),
        ("failed", Json::number(failed)),
        ("unsupported", Json::number(unsupported)),
        ("cases", Json::Array(cases)),
    ]))
}

fn run_case(
    suite: &Path,
    binary: &Path,
    programs: &Path,
    budget: &Scratch<'_>,
    deadline: Instant,
    (case, caller): (&Case, &Caller),
    clock: Option<&crate::clock::Clock>,
    supervisor_args: &[String],
) -> Result<Option<String>, String> {
    let scratch = budget.dir;
    let deadline = deadline.min(Instant::now() + case.timeout);
    let mut goldens = Goldens::for_case(suite, case)?;
    if (binary.ends_with("hostname") || binary.ends_with("dnsdomainname"))
        && goldens.out == b"{interface-addresses}\n"
    {
        goldens.out = fixture::interface_list().map_err(|e| format!("interface fixture: {e}"))?;
        goldens.out.push(b'\n');
    }
    compare::system(&mut goldens.out, |field| {
        let fields = bu_sys::system_fields().map_err(|e| format!("uname: {e}"))?;
        let index = "snrvm".find(field).ok_or("unknown uname field")?;
        Ok(fields[index].as_encoded_bytes().to_vec())
    })?;
    // No process of the btest account, such as one that an earlier case left, can enter the
    // folder before that account gets it.
    let closed = matches!(caller, Caller::Unprivileged(..));
    DirBuilder::new()
        .mode(if closed { 0o700 } else { 0o755 })
        .create(scratch)
        .map_err(|e| format!("{}: {e}", scratch.display()))?;
    if let Some(fixture) = &case.fixture {
        let path = suite.join("fixtures").join(format!("{fixture}.json"));
        let spec = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Fixture::parse(&spec)?
            .materialize(scratch)
            .map_err(|e| format!("materialize {fixture}: {e}"))?;
    }
    let input = suite.join("inputs").join(format!("{}.in", case.input_id()));
    let mut tree = case
        .env
        .get("BTEST_PROCESS")
        .map(|_| Tree::start(case, scratch, File::open(std::env::current_exe()?)?))
        .transpose()
        .map_err(|e| format!("process fixture: {e}"))?;
    let mut args = case.argv.clone();
    if (binary.ends_with("ping") || binary.ends_with("traceroute")) && case.id == "gateway" {
        let gateway = fixture::gateway().map_err(|e| format!("default route: {e}"))?;
        *args.last_mut().ok_or("missing destination")? = gateway.to_string().into();
        compare::gateway(&mut goldens.out, gateway);
    }
    if binary.ends_with("fallocate") && case.id == "mixed" {
        use std::io::{Seek, SeekFrom};
        let mut file = File::options()
            .write(true)
            .open(scratch.join("data"))
            .map_err(|e| e.to_string())?;
        file.write_all(b"X")
            .and_then(|_| file.seek(SeekFrom::End(-1)))
            .and_then(|_| file.write_all(b"Y"))
            .map_err(|e| e.to_string())?;
    }
    let mut held = None;
    if binary.ends_with("lslocks") && matches!(case.id.as_str(), "held" | "excluded") {
        let path = scratch.join(OsString::from_vec(b"lock\xff".to_vec()));
        let file = File::create_new(&path).map_err(|e| e.to_string())?;
        file.set_len(4097).map_err(|e| e.to_string())?;
        if let Some(prefix) = goldens.out.strip_suffix(b"{path}\n") {
            goldens.out = [
                prefix,
                scratch.as_os_str().as_encoded_bytes(),
                b"/lock\\xff\n",
            ]
            .concat();
        }
        bu_sys::lock_exclusive(file.as_fd()).map_err(|e| e.to_string())?;
        held = Some(file);
        for arg in &mut args {
            if arg == "{owner}" {
                *arg = std::process::id().to_string().into();
            }
        }
    }
    let routing = crate::console::Console::prepare(case, binary, &mut args, scratch, &mut goldens)
        .map_err(|e| format!("console fixture: {e}"))?;
    if let Some(clock) = clock {
        clock.expand(&mut args, &mut goldens.out);
    }
    if let Some(t) = &tree {
        goldens.out = t.expand(&goldens.out);
        goldens.err = t.expand(&goldens.err);
        for arg in &mut args {
            *arg = OsString::from_vec(t.expand(arg.as_encoded_bytes()));
        }
    }
    let stdin = if let Some(spec) = &case.fuzz {
        let data = spec.input(&input)?;
        // Keep stdin open without adding a visible fixture or following a link.
        let path = scratch.join(".btest-input");
        let mut file = File::create_new(&path).map_err(|e| e.to_string())?;
        fs::remove_file(&path).map_err(|e| e.to_string())?;
        use std::io::Seek;
        file.write_all(&data)
            .and_then(|_| file.rewind())
            .map_err(|e| e.to_string())?;
        Stdio::from(file)
    } else {
        match File::open(&input) {
            Ok(file) => Stdio::from(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Stdio::null(),
            Err(e) => return Err(format!("{}: {e}", input.display())),
        }
    };
    let stdout = match case.stdout {
        // Rust may reopen missing stdio. A pipe's read end stays open but
        // Breenix rejects writes to it with EBADF.
        Stdout::Closed => {
            let (reader, _) = io::pipe().map_err(|e| format!("create closed-stdout pipe: {e}"))?;
            Stdio::from(reader)
        }
        _ => Stdio::piped(),
    };
    let mut command = crate::terminal::command(binary.as_os_str(), case.script.as_ref())
        .map_err(|e| e.to_string())?;
    let console = crate::vt::Console::prepare(
        case,
        binary,
        &mut command,
        &mut args,
        &mut goldens,
        deadline,
    )
    .map_err(|e| format!("console fixture: {e}"))?;
    let mut path = OsString::from("/usr/bin:/bin");
    if binary.ends_with("flock") || binary.ends_with("strace") {
        // The cases of flock start a second flock, which must also be the staged one, and
        // those of strace the program that they trace.
        let staged = binary.parent().ok_or("no staging directory")?;
        path = [staged.as_os_str(), ":".as_ref(), &path]
            .into_iter()
            .collect();
    }
    command
        .current_dir(scratch)
        .env_clear()
        .env("PATH", path)
        .env("HOME", scratch)
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .envs(case.env.iter().filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "BTEST_KEYBOARD"
                    | "BTEST_ROOT"
                    | "BTEST_HOST_INITIAL"
                    | "BTEST_HOST_EXPECT"
                    | "BTEST_IPC"
                    | "BTEST_PROCESS"
                    | "BTEST_EXIT_ON"
                    | "BTEST_STDOUT_LINES"
                    | "BTEST_TIME"
                    | "BTEST_TERMINAL"
                    | "BTEST_KMSG"
                    | "BTEST_CONSOLE"
                    | "BTEST_VT"
                    | "BTEST_UNPRIVILEGED"
                    | "BTEST_ACCOUNTS"
                    | accounts::INSTALLED
            )
        }))
        .args(args)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::piped());
    match caller {
        Caller::Root => {}
        &Caller::Unprivileged(uid, gid) => {
            give(scratch, uid, gid).map_err(|e| format!("{}: {e}", scratch.display()))?;
            // Std clears the supplementary groups before it changes the user.
            command.uid(uid).gid(gid);
        }
        Caller::Accounts => {
            // The program itself runs in the new root, not a job wrapper.
            if command.get_program() != binary.as_os_str() {
                return Err("BTEST_ACCOUNTS cannot run a job-control script".into());
            }
            accounts::prepare_root(scratch, binary, programs)
                .map_err(|e| format!("account fixture: {e}"))?;
            command.env("HOME", "/");
            bu_sys::launch::root_at_working_dir(&mut command);
        }
    }
    if case.env.get("SHELL").is_some_and(|v| v == "{probe}") && routing.is_some() {
        command.env("SHELL", std::env::current_exe().map_err(|e| e.to_string())?);
    }
    let mut caps = RESOURCE_CAPS;
    if let Some(spec) = &case.fuzz {
        command.env("BTEST_STEP_LIMIT", spec.steps.to_string());
        for (resource, cap) in &mut caps {
            if matches!(resource, bu_sys::Resource::AddressSpace) {
                *cap = (*cap).min(spec.memory);
            }
        }
    }
    bu_sys::prepare_case_child(&mut command, &caps);
    budget.check()?;
    let terminal = if case.env.contains_key("BTEST_TERMINAL") {
        if matches!(case.stdout, Stdout::Closed) {
            return Err("terminal requires open stdout".into());
        }
        command.env("TERM", "xterm");
        Some(input.as_path())
    } else {
        None
    };
    let object = crate::ipc::Object::create(case).map_err(|e| format!("IPC fixture: {e}"))?;
    let mut log = crate::kmsg::Log::prepare(case).map_err(|e| format!("log fixture: {e}"))?;
    let mut keyboard = crate::keyboard::Fixture::prepare(case, binary, &mut command)
        .map_err(|e| format!("keyboard setup: {e}"))?;
    let mount = if (binary.ends_with("mountpoint") || binary.ends_with("umount"))
        && case.env.contains_key("BTEST_ROOT")
    {
        // A case that names the mount and succeeds has detached it.
        let detached = goldens.status == "0" && case.argv.last().is_some_and(|arg| arg == "mnt");
        Some(
            mount_fixture::ScratchMount::start(
                scratch,
                binary,
                &case.id,
                detached,
                &mut goldens.out,
            )
            .map_err(|e| format!("mount fixture: {e}"))?,
        )
    } else {
        None
    };
    let program = binary.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let failed = if matches!((program, case.id.as_str()), ("ftpd" | "telnetd", "refusal")) {
        Some(match fs::metadata(bu_utmp::FAILED) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.to_string()),
        })
    } else {
        None
    };
    let client =
        daemon::Client::prepare(&mut command, program, &case.id).map_err(|e| e.to_string())?;
    let peer = crate::peer::Peer::start(
        binary.file_name().and_then(|s| s.to_str()).unwrap_or(""),
        &case.id,
    )
    .map_err(|e| e.to_string())?;
    let mut family = Vec::new();
    let result = if let Some(console) = routing {
        console.run(|| {
            execute(
                &mut command,
                deadline,
                case.stdout,
                terminal,
                &mut log,
                (None, None, None),
                budget,
            )
        })?
    } else if let Some(console) = console {
        console
            .run(case, || {
                execute(
                    &mut command,
                    deadline,
                    case.stdout,
                    terminal,
                    &mut log,
                    (None, None, None),
                    budget,
                )
            })
            .map_err(|e| format!("console fixture: {e}"))?
    } else if let Some(script) = &case.script {
        let bytes = input
            .try_exists()
            .map_err(|e| e.to_string())?
            .then(|| fs::read(input))
            .transpose()
            .map_err(|e| e.to_string())?;
        crate::terminal::run(&mut command, script, deadline, bytes.as_deref())
            .map_err(|e| e.to_string())
    } else {
        execute(
            &mut command,
            deadline,
            case.stdout,
            terminal,
            &mut log,
            (keyboard.as_mut(), tree.as_mut(), failed.map(|_| &mut family)),
            budget,
        )
    };
    client
        .finish()
        .map_err(|e| format!("daemon exchange: {e}"))?;
    if let Some(offset) = failed {
        verify_refusal(program, offset, &family).map_err(|e| format!("btmp: {e}"))?;
    }
    peer.finish().map_err(|e| e.to_string())?;
    if let Some(mount) = mount {
        mount.verify().map_err(|e| format!("mount state: {e}"))?;
    }
    if let Some(mut fixture) = keyboard {
        let check = result.as_ref().ok().map(|_| fixture.check()).transpose();
        fixture
            .restore()
            .map_err(|e| format!("keyboard restore: {e}"))?;
        check.map_err(|e| format!("keyboard check: {e}"))?;
    }
    let check = log.finish();
    log.restore().map_err(|e| format!("restore console: {e}"))?;
    let (status, mut out, err) = result?;
    drop(held);
    if binary.ends_with("fallocate") && status.success() {
        h2::allocation(&case.id, scratch)?;
    }
    if binary.ends_with("slabtop") && case.id == "names" {
        out = h2::slab_rows(&out).map_err(|e| e.to_string())?;
    }
    if let Some(object) = &object {
        out = object
            .normalize(&out, supervisor_args)
            .map_err(|e| format!("IPC fixture: {e}"))?;
    }
    check.map_err(|e| format!("log fixture: {e}"))?;
    if let Some(t) = tree {
        if binary.ends_with("snice") && case.id == "change" {
            let expected = case
                .argv
                .first()
                .and_then(|arg| arg.to_str()?.parse().ok())
                .ok_or("missing snice value")?;
            t.check_nice(expected).map_err(|e| e.to_string())?;
        }
        t.finish().map_err(|e| e.to_string())?
    }
    compare::check(case, binary, scratch, goldens, status, &out, &err)
}

struct ChildGroup {
    child: Child,
    closed: bool,
}

impl ChildGroup {
    fn terminate(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        let group = bu_sys::kill_process_group(self.child.id());
        // Always reap the child, even if group signaling failed.
        if self.child.try_wait()?.is_none() {
            self.child.kill()?;
        }
        self.child.wait()?;
        self.closed = true;
        group
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

struct Stream<R> {
    reader: Option<R>,
    bytes: Vec<u8>,
    prefix: Option<usize>,
}

impl<R: Read + AsFd> Stream<R> {
    fn new(reader: Option<R>, prefix: Option<usize>) -> io::Result<Self> {
        if let Some(reader) = &reader {
            bu_sys::nonblocking(reader.as_fd())?;
        }
        Ok(Self {
            reader,
            bytes: Vec::new(),
            prefix,
        })
    }

    fn drain(&mut self) -> io::Result<()> {
        let mut buffer = [0; 8192];
        // Limit the work per poll so an infinite writer cannot starve the deadline.
        for _ in 0..8 {
            let Some(reader) = &mut self.reader else {
                break;
            };
            let limit = self.prefix.unwrap_or(MAX_OUTPUT + 1) - self.bytes.len();
            let count = limit.min(buffer.len());
            match reader.read(&mut buffer[..count]) {
                Ok(0) => self.reader = None,
                Ok(n) => {
                    self.bytes.extend_from_slice(&buffer[..n]);
                    if self.prefix == Some(self.bytes.len()) {
                        self.reader = None;
                    } else if self.bytes.len() > MAX_OUTPUT {
                        return Err(io::Error::other("captured output exceeds 1 MiB"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Make an account the owner of a folder and of all that is in it, the symbolic links
/// themselves and not what they name. The account can enter the folder only after that.
fn give(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let folder = Entry { parent: None, name: path }.open_directory()?;
    each_inside(&folder, &mut |found| match found {
        Inside::Folder(folder) => fchown(folder, Some(uid), Some(gid)),
        Inside::Other(entry) => entry.set_owner_nofollow(uid, gid),
    })?;
    folder.set_permissions(fs::Permissions::from_mode(0o755))?;
    fchown(&folder, Some(uid), Some(gid))
}

enum Inside<'a> {
    Folder(&'a File),
    Other(&'a Entry<'a>),
}

/// Visit all that is below an open folder, each folder after what is in it. Every entry is
/// reached from its open parent and no link is followed, so another process that puts a link
/// in the place of a folder leads nowhere else.
fn each_inside(folder: &File, visit: &mut dyn FnMut(Inside<'_>) -> io::Result<()>) -> io::Result<()> {
    for name in bu_sys::directory_names(folder)? {
        let entry = Entry { parent: Some(folder), name: Path::new(&name) };
        match entry.open_directory() {
            Ok(inner) => {
                each_inside(&inner, visit)?;
                visit(Inside::Folder(&inner))?;
            }
            // ENOTDIR of a file, and ELOOP or ENOTDIR of a link.
            Err(_) if !entry.status()?.is_dir() => visit(Inside::Other(&entry))?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[test]
fn a_link_in_the_place_of_a_folder_leads_nowhere() {
    use std::os::unix::fs::{symlink, MetadataExt};
    let root = std::env::temp_dir().join(format!("btest-give-{}", std::process::id()));
    let work = root.join("work");
    let outside = root.join("outside");
    for folder in [work.join("a/deep"), work.join("b"), work.join("c"), outside.clone()] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(outside.join("kept"), "").unwrap();
    fs::write(work.join("a/deep/file"), "").unwrap();
    symlink(&outside, work.join("link")).unwrap();
    let node = |path: &Path| fs::symlink_metadata(path).unwrap().ino();
    let theirs = [node(&outside), node(&outside.join("kept"))];
    let folder = Entry { parent: None, name: &work }.open_directory().unwrap();
    let mut seen = Vec::new();
    // As soon as the first is visited, links stand where the listed folders were.
    each_inside(&folder, &mut |found| {
        seen.push(match found {
            Inside::Folder(folder) => folder.metadata()?.ino(),
            Inside::Other(entry) => entry.status()?.st_ino,
        });
        for name in ["a", "b", "c"] {
            if fs::symlink_metadata(work.join(name))?.is_dir() {
                fs::rename(work.join(name), root.join(format!("moved-{name}")))?;
                symlink(&outside, work.join(name))?;
            }
        }
        Ok(())
    })
    .unwrap();
    assert!(seen.len() >= 4, "{seen:?}");
    assert!(theirs.iter().all(|ino| !seen.contains(ino)), "{seen:?} has one of {theirs:?}");
    fs::remove_dir_all(root).unwrap();
}

fn execute(
    command: &mut Command,
    deadline: Instant,
    stdout: Stdout,
    terminal: Option<&Path>,
    log: &mut crate::kmsg::Log,
    (mut keyboard, mut tree, mut family): (
        Option<&mut crate::keyboard::Fixture>,
        Option<&mut Tree>,
        Option<&mut Vec<u32>>,
    ),
    budget: &Scratch<'_>,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    if Instant::now() >= deadline {
        return Err("case or suite timeout before spawn".into());
    }
    let pty = terminal
        .map(|input| -> io::Result<_> {
            let (mut master, slave) = bu_sys::process::terminal_pair()?;
            let mut attrs = bu_sys::terminal_attributes(slave.as_fd())
                .map_err(|_| io::Error::other("terminal attributes"))?;
            bu_sys::terminal::cfmakeraw(&mut attrs);
            bu_sys::set_terminal_attributes(slave.as_fd(), bu_sys::terminal::TCSANOW, &attrs)
                .map_err(|_| io::Error::other("raw terminal"))?;
            command.stdin(slave.try_clone()?).stdout(slave);
            bu_sys::nonblocking(master.as_fd())?;
            if input.try_exists()? {
                master.write_all(&fs::read(input)?)?
            }
            Ok(master)
        })
        .transpose()
        .map_err(|e| format!("terminal: {e}"))?;
    let mut group = ChildGroup {
        child: command.spawn().map_err(|e| format!("spawn case: {e}"))?,
        closed: false,
    };
    let prefix = if let Stdout::Prefix(bytes) = stdout {
        Some(bytes)
    } else {
        None
    };
    // Release the parent's slave copies so the master can observe hangup.
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let output = pty.or_else(|| {
        group
            .child
            .stdout
            .take()
            .map(|p| File::from(OwnedFd::from(p)))
    });
    let mut out = Stream::new(output, prefix).map_err(|e| format!("stdout: {e}"))?;
    let mut err =
        Stream::new(group.child.stderr.take(), None).map_err(|e| format!("stderr: {e}"))?;
    let mut status = None;
    loop {
        if Instant::now() >= deadline {
            group
                .terminate()
                .map_err(|e| format!("case timed out, group cleanup failed: {e}"))?;
            return Err("case timed out, process group terminated".into());
        }
        match out.drain() {
            // read(2) on a PTY master can report EIO at slave close (libc crate EIO).
            Err(e) if terminal.is_some() && e.raw_os_error() == Some(bu_sys::errno::EIO) => {
                out.reader = None
            }
            Err(e) => return Err(format!("stdout: {e}")),
            Ok(()) => (),
        }
        err.drain().map_err(|e| format!("stderr: {e}"))?;
        if status.is_none() {
            budget.check()?;
            // The process of the case, and each one that it starts.
            if let Some(family) = family.as_mut() {
                let parent = group.child.id();
                let children = bu_proc::Proc::new("/").select(|stat| stat.ppid == parent);
                let children = children.unwrap_or_default().into_iter().map(|stat| stat.pid);
                for pid in children.chain([parent]) {
                    if !family.contains(&pid) {
                        family.push(pid);
                    }
                }
            }
            if let Some(tree) = tree.as_mut() {
                tree.observe(&out.bytes)
                    .map_err(|e| format!("process fixture: {e}"))?;
            }
            if let Some(fixture) = keyboard.as_mut() {
                fixture
                    .observe(&err.bytes, &out.bytes, group.child.id())
                    .map_err(|e| format!("keyboard input: {e}"))?;
            }
            log.observe(&out.bytes, &mut group.child)
                .map_err(|e| format!("log follower: {e}"))?;
            status = group
                .child
                .try_wait()
                .map_err(|e| format!("wait for case: {e}"))?;
            if status.is_some() {
                group
                    .terminate()
                    .map_err(|e| format!("clean up case process group: {e}"))?;
            }
        }
        if let Some(status) = status {
            if out.reader.is_none() && err.reader.is_none() {
                return Ok((status, out.bytes, err.bytes));
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}
