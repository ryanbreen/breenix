//! Runs the shell acid battery's scripts and reports exactly what they did.
//!
//! `shell-acid-runner STAGE WORK SHELL [OPTION...]` reads `STAGE/plan`, runs
//! each script in it under a copy of SHELL named `sh`, with those options, and
//! writes one line per case: the path, how the shell ended, and its standard
//! output and error in hex. It does not compare them. `scripts/shell-acid.py`
//! does that for each host.
//!
//! Under the name of a helper it is that helper. The cases expect these
//! programs, and they are written here from how the cases use them.
use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt, process::CommandExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Smoosh's and then the Oils spec files' helpers.
const HELPERS: [&str; 6] = ["argv", "fds", "getenv", "readdir", "argv.py", "printenv.py"];
/// How long a background process may keep the output open after the shell ends.
const GRACE: Duration = Duration::from_secs(3);
const CAPTURE: usize = 1 << 20;
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// The paths outside the work directory that some Oils cases write to.
const FIXED: [&str; 3] = ["/tmp/oil-spec-test", "/tmp/spam", "/tmp/eggs"];

#[repr(C)]
struct Limits {
    soft: u64,
    hard: u64,
}

extern "C" {
    fn setsid() -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
    fn umask(mode: u32) -> u32;
    fn signal(number: i32, action: usize) -> usize;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
    fn getrlimit(resource: i32, limits: *mut Limits) -> i32;
    fn setrlimit(resource: i32, limits: *const Limits) -> i32;
}

const SIGKILL: i32 = 9;
const F_GETFD: i32 = 1;
const RLIMIT_NOFILE: i32 = if cfg!(target_os = "macos") { 8 } else { 7 };
/// One case picks its path by this limit, so the hosts share one value.
const DESCRIPTORS: u64 = 1024;

fn main() -> ExitCode {
    let mut args = env::args_os();
    let name = args.next().unwrap_or_default();
    let name = Path::new(&name).file_name().unwrap_or_default().to_owned();
    let args: Vec<Vec<u8>> = args.map(|arg| arg.as_bytes().to_vec()).collect();
    let result = if HELPERS.iter().any(|helper| name == *helper) {
        helper(
            &env::args_os().next().unwrap_or_default(),
            &name.to_string_lossy(),
            &args,
        )
    } else if let [stage, work, shell, options @ ..] = &args[..] {
        let path = |bytes: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
        run(&path(stage), &path(work), &path(shell), options)
    } else {
        Err(io::Error::other(
            "usage: shell-acid-runner STAGE WORK SHELL [OPTION...]",
        ))
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shell-acid-runner: {error}");
            ExitCode::from(2)
        }
    }
}

/// How the plan says to run a case.
struct Case<'a> {
    from_stdin: bool,
    locale: &'a str,
    directory: &'a str,
    limit: Duration,
}

/// Directories that this run created, removed when it ends.
struct Taken(Vec<PathBuf>);

impl Drop for Taken {
    fn drop(&mut self) {
        for path in &self.0 {
            if let Err(error) = remove(path) {
                eprintln!(
                    "shell-acid-runner: cannot remove {}: {error}",
                    path.display()
                );
            }
        }
    }
}

/// Create each path, and refuse one that exists, because it is someone else's.
fn take<'a>(paths: impl IntoIterator<Item = &'a Path>) -> io::Result<Taken> {
    let mut taken = Taken(Vec::new());
    for path in paths {
        fs::create_dir(path).map_err(|error| {
            let path = path.display();
            io::Error::new(error.kind(), format!("a case writes to {path}: {error}"))
        })?;
        taken.0.push(path.to_owned());
    }
    Ok(taken)
}

fn run(stage: &Path, work: &Path, shell: &Path, options: &[Vec<u8>]) -> io::Result<()> {
    // SAFETY: These calls change only this process's own settings, before it
    // starts a thread or a child. Each signal number is valid, and 0 is SIG_DFL.
    unsafe {
        umask(0o022);
        // An ignored signal stays ignored in a script, so `trap` would not work.
        for number in [1, 2, 3, 13, 15] {
            signal(number, 0);
        }
        let mut limits = Limits { soft: 0, hard: 0 };
        if getrlimit(RLIMIT_NOFILE, &mut limits) != 0 {
            return Err(io::Error::last_os_error());
        }
        limits.soft = limits.hard.min(DESCRIPTORS);
        if setrlimit(RLIMIT_NOFILE, &limits) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let plan = fs::read_to_string(stage.join("plan"))?;
    let mut scripts = Vec::new();
    for line in plan.lines() {
        scripts.push(fs::read(
            stage.join(line.split('\t').next().unwrap_or_default()),
        )?);
    }
    let _taken = take(FIXED.iter().map(Path::new).filter(|path| {
        let path = path.as_os_str().as_bytes();
        let names = |script: &Vec<u8>| script.windows(path.len()).any(|bytes| bytes == path);
        scripts.iter().any(names)
    }))?;
    // The directory must be new, so that it cannot hold another run's files.
    fs::create_dir(work)?;
    let work = work.canonicalize()?;
    let bin = work.join("bin");
    let util = work.join("util");
    fs::create_dir(&bin)?;
    fs::create_dir(&util)?;
    copy_program(shell, &bin.join("sh"))?;
    let own = env::current_exe()?;
    for helper in HELPERS {
        let dir = if helper.ends_with(".py") { &bin } else { &util };
        copy_program(&own, &dir.join(helper))?;
    }
    for (number, line) in plan.lines().enumerate() {
        let bad = || io::Error::other(format!("bad plan line: {line}"));
        let [case, input, locale, directory, limit] = line.split('\t').collect::<Vec<_>>()[..]
        else {
            return Err(bad());
        };
        let how = Case {
            from_stdin: input == "stdin",
            locale,
            directory,
            limit: Duration::from_secs(limit.parse().map_err(|_| bad())?),
        };
        let home = work.join(format!("case-{number}"));
        let (end, out, err) = run_case(&stage.join(case), &how, options, &home, &bin, &util)
            .map_err(|error| io::Error::other(format!("{case}: {error}")))?;
        writeln!(io::stdout(), "{case}\t{end}\t{}\t{}", hex(&out), hex(&err))?;
        if let Err(error) = remove(&home) {
            eprintln!("shell-acid-runner: {case}: cannot remove its directory: {error}");
        }
    }
    remove(&work)
}

fn copy_program(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o755))
}

/// A case can leave a directory that its owner cannot enter.
fn remove(path: &Path) -> io::Result<()> {
    if fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    let mut left = vec![path.to_owned()];
    while let Some(dir) = left.pop() {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                left.push(entry.path());
            }
        }
    }
    fs::remove_dir_all(path)
}

fn run_case(
    script: &Path,
    case: &Case,
    options: &[Vec<u8>],
    root: &Path,
    bin: &Path,
    util: &Path,
) -> io::Result<(String, Vec<u8>, Vec<u8>)> {
    let cwd = root.join("cwd");
    let home = root.join("home");
    fs::create_dir_all(&cwd)?;
    fs::create_dir(&home)?;
    if case.directory != "-" {
        fs::create_dir(cwd.join(case.directory))?;
    }
    let shell = bin.join("sh");
    let mut path = bin.as_os_str().to_owned();
    path.push(":");
    path.push(PATH);
    let mut command = Command::new(&shell);
    command.args(options.iter().map(|option| OsStr::from_bytes(option)));
    if case.from_stdin {
        command.stdin(fs::File::open(script)?);
    } else {
        command.arg(script).stdin(Stdio::null());
    }
    command
        .current_dir(&cwd)
        .env_clear()
        .envs([
            ("PATH", path.as_os_str()),
            ("HOME", home.as_os_str()),
            ("TMP", cwd.as_os_str()),
        ])
        .envs([
            ("SH", shell.as_os_str()),
            ("TEST_SHELL", shell.as_os_str()),
            ("TEST_UTIL", util.as_os_str()),
        ])
        .envs([("LOGNAME", "acid"), ("LC_ALL", case.locale), ("TZ", "UTC")])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and does not allocate.
    unsafe {
        command.pre_exec(|| match setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let deadline = Instant::now() + case.limit;
    let mut child = command.spawn()?;
    let (done, finished) = mpsc::channel();
    let out = capture(child.stdout.take(), done.clone());
    let err = capture(child.stderr.take(), done);
    let end = wait(&mut child, deadline)?;
    // A background job can still write for a moment after the shell ends.
    let mut open = 2;
    for limit in [GRACE, Duration::from_secs(1)] {
        let deadline = Instant::now() + limit;
        while open > 0 {
            match finished.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(()) => open -= 1,
                Err(_) => break,
            }
        }
        // SAFETY: The child led its own process group, which only its
        // descendants can join, and kill(2) takes no pointers.
        unsafe { kill(-(child.id() as i32), SIGKILL) };
    }
    let take =
        |stream: &Mutex<Vec<u8>>| stream.lock().map(|bytes| bytes.clone()).unwrap_or_default();
    Ok((end, take(&out), take(&err)))
}

/// Read a stream to its end and keep up to CAPTURE bytes of it.
fn capture(
    stream: Option<impl Read + Send + 'static>,
    done: mpsc::Sender<()>,
) -> Arc<Mutex<Vec<u8>>> {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::clone(&kept);
    thread::spawn(move || {
        let mut buffer = [0; 8192];
        let mut stream = stream;
        while let Some(source) = &mut stream {
            match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if let Ok(mut bytes) = shared.lock() {
                        let room = CAPTURE.saturating_sub(bytes.len()).min(count);
                        bytes.extend(&buffer[..room]);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = done.send(());
    });
    kept
}

/// How the shell ended: `exit N`, `signal N`, or `timeout`.
fn wait(child: &mut Child, deadline: Instant) -> io::Result<String> {
    loop {
        let status = child.try_wait()?;
        // Read after the status, so that an exit counts only if it was in time.
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok("timeout".to_owned());
        }
        if let Some(status) = status {
            return Ok(match (status.code(), status.signal()) {
                (Some(code), _) => format!("exit {code}"),
                (None, Some(number)) => format!("signal {number}"),
                (None, None) => "unknown".to_owned(),
            });
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn helper(argv0: &std::ffi::OsStr, name: &str, args: &[Vec<u8>]) -> io::Result<()> {
    let mut out = Vec::new();
    match name {
        "argv" => {
            let words = std::iter::once(argv0.as_bytes()).chain(args.iter().map(Vec::as_slice));
            for (index, word) in words.enumerate() {
                out.extend(format!("argv[{index}] = \"").into_bytes());
                out.extend(word);
                out.extend(b"\";\n");
            }
        }
        "fds" => {
            let number = |index: usize, default| {
                args.get(index).map_or(Ok(default), |arg| {
                    String::from_utf8_lossy(arg)
                        .parse::<i32>()
                        .map_err(io::Error::other)
                })
            };
            for fd in number(0, 0)?..=number(1, 9)? {
                // SAFETY: F_GETFD takes no third argument and only reads.
                let open = unsafe { fcntl(fd, F_GETFD) } != -1;
                out.extend(format!("{fd} {}\n", if open { "open" } else { "closed" }).into_bytes());
            }
        }
        "getenv" => {
            for arg in args {
                out.extend(arg);
                match env::var_os(std::ffi::OsStr::from_bytes(arg)) {
                    Some(value) => {
                        out.extend(b"='");
                        out.extend(value.as_bytes());
                        out.extend(b"'\n");
                    }
                    None => out.extend(b" is unset\n"),
                }
            }
        }
        "readdir" => {
            // The standard library leaves out the first two, which each
            // directory on these hosts has.
            out.extend(b".\n..\n");
            for entry in fs::read_dir(".")? {
                out.extend(entry?.file_name().as_bytes());
                out.push(b'\n');
            }
        }
        "argv.py" => {
            let words: Vec<_> = args.iter().map(|arg| python_repr(arg)).collect();
            out.extend(format!("[{}]\n", words.join(", ")).into_bytes());
        }
        _ => {
            for arg in args {
                match env::var_os(std::ffi::OsStr::from_bytes(arg)) {
                    Some(value) => out.extend(value.as_bytes()),
                    None => out.extend(b"None"),
                }
                out.push(b'\n');
            }
        }
    }
    io::stdout().write_all(&out)
}

/// A byte string as Python 2 shows it in a list, which is what the cases expect.
fn python_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut text = String::from(quote);
    for &byte in bytes {
        match byte {
            b'\\' => text.push_str("\\\\"),
            b'\t' => text.push_str("\\t"),
            b'\n' => text.push_str("\\n"),
            b'\r' => text.push_str("\\r"),
            b' '..=b'~' if char::from(byte) == quote => text.extend(['\\', quote]),
            b' '..=b'~' => text.push(char::from(byte)),
            _ => text.push_str(&format!("\\x{byte:02x}")),
        }
    }
    text.push(quote);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary(name: &str) -> PathBuf {
        env::temp_dir().join(format!("shell-acid-runner-{name}-{}", std::process::id()))
    }

    #[test]
    fn an_exit_seen_after_the_deadline_is_a_timeout() -> io::Result<()> {
        let mut child = Command::new("true").spawn()?;
        child.wait()?;
        let now = Instant::now();
        assert_eq!(wait(&mut child, now + Duration::from_secs(3600))?, "exit 0");
        assert_eq!(wait(&mut child, now)?, "timeout");
        Ok(())
    }

    /// Creates `root`, which must not exist, and removes only what it made there.
    fn check_take(root: &Path) -> io::Result<()> {
        let (free, used) = (root.join("free"), root.join("used"));
        fs::create_dir(root)?;
        fs::create_dir(&used)?;
        fs::write(used.join("keep"), "")?;
        assert!(take([free.as_path(), used.as_path()]).is_err());
        assert!(used.join("keep").exists() && !free.exists());

        let taken = take([free.as_path()])?;
        fs::write(free.join("left"), "")?;
        drop(taken);
        assert!(!free.exists());
        fs::remove_file(used.join("keep"))?;
        fs::remove_dir(used)?;
        fs::remove_dir(root)
    }

    #[test]
    fn an_existing_path_is_refused_and_kept() -> io::Result<()> {
        check_take(&temporary("take"))
    }

    #[test]
    fn the_check_above_keeps_a_directory_it_did_not_make() -> io::Result<()> {
        let root = temporary("collision");
        let prior = root.join("prior.txt");
        fs::create_dir(&root)?;
        fs::write(&prior, "prior")?;
        let refused = check_take(&root).map_err(|error| error.kind());
        assert_eq!(refused, Err(io::ErrorKind::AlreadyExists));
        assert_eq!(fs::read(&prior)?, b"prior");
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        fs::remove_file(prior)?;
        fs::remove_dir(root)
    }
}
