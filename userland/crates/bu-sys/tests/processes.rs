//! ARM64 probes on macOS 27.0.1 and Linux 7.0.14 in the pinned image.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
use bu_sys::{
    handlers::{caught, time_limit::TimeLimit},
    launch,
    process::*,
    signal::*,
};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::process::CommandExt,
    },
    process::Command,
    time::{Duration, Instant},
};

fn child(test: &str, stage: &str) -> io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--exact", test, "--nocapture"])
        .env("PROCESS_STAGE", stage);
    Ok(cmd)
}

#[test]
fn priority_selectors() -> io::Result<()> {
    use Scope::*;
    if std::env::var_os("PROCESS_STAGE").is_none() {
        let next = (getpriority(Process, 0)? + 1).min(19);
        let mut cmd = child("priority_selectors", &next.to_string())?;
        launch::new_session(&mut cmd, false);
        // The Linux test harness creates a worker thread with the inherited
        // nice value.
        // SAFETY: the callback owns an integer and makes one setpriority
        // system call. Std cannot set a child's priority.
        unsafe {
            cmd.pre_exec(move || setpriority(Process, 0, next));
        }
        assert!(cmd.status()?.success());
        return Ok(());
    }
    let pid = std::process::id();
    let old = getpriority(Process, pid)?;
    assert_eq!(old, getpriority(Group, pid)?);
    assert_eq!(
        getpriority(User, 0)?,
        getpriority(User, bu_sys::user_ids().0)?
    );
    assert!(getpriority(Process, i32::MAX as u32).is_err());
    let next = std::env::var("PROCESS_STAGE").unwrap().parse().unwrap();
    assert_eq!(old, next);
    setpriority(Process, pid, next)?;
    assert_eq!(getpriority(Process, 0)?, next);
    assert_eq!(getpriority(Group, 0)?, next);
    Ok(())
}

#[test]
fn lock_operations() -> io::Result<()> {
    let path = std::env::temp_dir().join(format!("flock-{}", std::process::id()));
    let a = File::create_new(&path)?;
    let b = File::options().read(true).write(true).open(&path)?;
    std::fs::remove_file(path)?;
    flock(a.as_fd(), LOCK_SH)?;
    launch::lock_number(b.as_raw_fd(), LOCK_SH | LOCK_NB)?;
    flock(b.as_fd(), LOCK_UN)?;
    assert_eq!(
        flock(b.as_fd(), LOCK_EX | LOCK_NB).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    flock(a.as_fd(), LOCK_UN)?;
    flock(b.as_fd(), LOCK_EX | LOCK_NB)
}

#[test]
#[cfg(target_os = "macos")]
fn unlock_pipe() -> io::Result<()> {
    let (_read, write) = io::pipe()?;
    let fd = write.as_raw_fd();
    assert!(launch::lock_number(fd, LOCK_EX | LOCK_NB).is_err());
    assert_eq!(
        launch::lock_number(-1, LOCK_UN).unwrap_err().raw_os_error(),
        Some(bu_sys::errno::EBADF)
    );
    launch::lock_number(fd, LOCK_UN)
}

#[test]
fn lock_timer() -> io::Result<()> {
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("lock_timer", "timer")?.status()?.success());
        return Ok(());
    }
    let timer = Itimerval {
        it_interval: Timeval {
            tv_sec: 7,
            tv_usec: 250000,
        },
        it_value: Timeval {
            tv_sec: 600,
            tv_usec: 0,
        },
    };
    setitimer(ITIMER_REAL, &timer, None)?;
    let mut current = Itimerval::default();
    getitimer(ITIMER_REAL, &mut current)?;
    assert!((1..=600).contains(&current.it_value.tv_sec));
    let mut previous = Itimerval::default();
    setitimer(ITIMER_REAL, &Itimerval::default(), Some(&mut previous))?;
    for sample in [current, previous] {
        assert_eq!(sample.it_interval.tv_sec, 7);
        assert_eq!(sample.it_interval.tv_usec, 250000);
        assert!((0..1_000_000).contains(&sample.it_value.tv_usec));
    }
    Ok(())
}

/// A limit puts back the alarm that a caller of the program set before, and an
/// alarm that comes first still counts.
#[test]
fn limit_and_alarm() -> io::Result<()> {
    if std::env::var_os("PROCESS_STAGE").is_none() {
        let mut cmd = child("limit_and_alarm", "limit")?;
        // The harness runs the test in a second thread. Only that one takes
        // the alarm.
        // SAFETY: the callback has no captures and makes async-signal-safe calls.
        // Std has no signal masks.
        unsafe {
            cmd.pre_exec(|| sigprocmask(SIG_BLOCK, Some(&sigmask(SIGALRM)), None));
        }
        assert!(cmd.status()?.success());
        return Ok(());
    }
    sigprocmask(SIG_SETMASK, Some(&0), None)?;
    let alarm = |tv_sec, tv_usec| {
        let it_value = Timeval { tv_sec, tv_usec };
        let next = Itimerval {
            it_value,
            ..Itimerval::default()
        };
        setitimer(ITIMER_REAL, &next, None)
    };
    let (input, _output) = io::pipe()?;
    let blocked = |limit: &TimeLimit| {
        // The second read begins after the alarm.
        for _ in 0..2 {
            let error = limit.read(&mut [0]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(limit.left(), None);
        }
        limit.interrupted()
    };
    let counted = Sigaction::counted();
    sigaction(SIGALRM, Some(&counted), None)?;
    alarm(600, 0)?;
    let limit = |time| TimeLimit::new(input.as_fd(), Instant::now() + time);
    assert!(!blocked(&limit(Duration::from_millis(20))?));
    let (mut timer, mut action) = (Itimerval::default(), Sigaction::default());
    getitimer(ITIMER_REAL, &mut timer)?;
    assert!((500..600).contains(&timer.it_value.tv_sec));
    assert_eq!(timer.it_interval.tv_sec + timer.it_interval.tv_usec, 0);
    sigaction(SIGALRM, None, Some(&mut action))?;
    assert_eq!(action.handler, counted.handler);
    assert_eq!(caught(SIGALRM), 0);
    alarm(0, 20_000)?;
    assert!(blocked(&limit(Duration::from_secs(60))?));
    assert_eq!(caught(SIGALRM), 1);
    Ok(())
}

#[test]
fn launcher_signals() -> io::Result<()> {
    extern "C" {
        fn siginterrupt(sig: i32, interrupt: i32) -> i32;
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    for (n, name) in [(SIGABRT, "ABRT"), (SIGIO, "IO"), (SIGUSR2, "USR2")] {
        let output = Command::new("/bin/kill")
            .args(["-l", &n.to_string()])
            .output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout.trim_ascii(), name.as_bytes());
        assert_eq!(signame(n), format!("SIG{name}"));
    }
    let mut saved = Sigaction::default();
    sigaction(SIGUSR2, None, Some(&mut saved))?;
    for flag in [0, 1] {
        // SAFETY: siginterrupt(3) takes two integers. Std has no signal
        // actions.
        assert_eq!(unsafe { siginterrupt(SIGUSR2, flag) }, 0);
        let mut action = Sigaction::default();
        sigaction(SIGUSR2, None, Some(&mut action))?;
        assert_eq!(action.flags & SA_RESTART != 0, flag == 0);
    }
    sigaction(SIGUSR2, Some(&saved), None)
}

#[test]
fn reused_handler() -> io::Result<()> {
    const SA_SIGINFO: u64 = if cfg!(target_os = "linux") { 4 } else { 0x40 };
    // Std installs a three-argument SIGSEGV handler before main. It resets
    // the action of a signal that is not a guard-page fault and returns.
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("reused_handler", "deliver")?.status()?.success());
        return Ok(());
    }
    let mut old = Sigaction::default();
    sigaction(SIGSEGV, None, Some(&mut old))?;
    assert_ne!(old.handler, SIG_DFL);
    // The argument count belongs to the handler, so it is not a flag here.
    assert_eq!(old.flags & SA_SIGINFO, 0);
    let wrong = Sigaction {
        flags: SA_SIGINFO,
        ..Sigaction::default()
    };
    let error = sigaction(SIGUSR2, Some(&wrong), None).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    let reused = Sigaction {
        handler: old.handler,
        ..Sigaction::default()
    };
    sigaction(SIGUSR2, Some(&reused), None)?;
    let mut installed = Sigaction::default();
    sigaction(SIGUSR2, None, Some(&mut installed))?;
    assert_eq!(installed.handler, old.handler);
    // Restoring the pager's previous handler keeps its arguments too.
    sigaction(SIGINT, Some(&reused), None)?;
    launch::with_pager_signals(|| Ok(()))?;
    extern "C" {
        fn raise(number: i32) -> i32;
    }
    for number in [SIGUSR2, SIGINT] {
        // The handler runs before raise returns, so a bad call ends the child.
        // SAFETY: raise(3) takes one integer. Std cannot send a signal.
        assert_eq!(unsafe { raise(number) }, 0);
    }
    Ok(())
}

#[test]
fn shielded_child() -> io::Result<()> {
    use std::os::unix::process::ExitStatusExt;
    // Dispositions are process-wide, so change them in a process of our own.
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("shielded_child", "parent")?.status()?.success());
        return Ok(());
    }
    sigaction(SIGINT, Some(&Sigaction::default()), None)?;
    sigaction(SIGQUIT, Some(&Sigaction::ignore()), None)?;
    let mut shell = Command::new("/bin/sh");
    // The shell survives QUIT, which its caller ignored, and dies of INT.
    shell.args(["-c", "kill -QUIT $$; kill -INT $$; exit 3"]);
    let status = launch::spawn_shielded(&mut shell)?.wait()?;
    assert_eq!(status.signal(), Some(SIGINT));
    for number in [SIGINT, SIGQUIT] {
        let mut own = Sigaction::default();
        sigaction(number, None, Some(&mut own))?;
        assert_eq!(own.handler, SIG_IGN);
    }
    Ok(())
}

#[test]
fn shared_descriptor() -> io::Result<()> {
    use std::io::Read;
    let (mut reader, writer) = io::pipe()?;
    let script = format!("echo shared >&{}", writer.as_raw_fd());
    let shell = || {
        let mut shell = Command::new("/bin/sh");
        shell
            .args(["-c", &script])
            .stderr(std::process::Stdio::null());
        shell
    };
    assert!(!shell().status()?.success());
    let mut sharing = shell();
    launch::share_descriptor(&mut sharing, writer.as_fd());
    assert!(sharing.status()?.success());
    // The flag changes only in the child.
    assert!(!shell().status()?.success());
    drop(writer);
    let mut text = String::new();
    reader.read_to_string(&mut text)?;
    assert_eq!(text, "shared\n");
    // Only a standard stream can be replaced.
    let error = launch::redirect(&reader, 3).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    Ok(())
}

#[test]
fn child_usage() -> io::Result<()> {
    if std::env::var_os("PROCESS_STAGE").is_some() {
        let mut memory = vec![0u8; 16 * 1024 * 1024];
        for page in memory.chunks_mut(4096) {
            page[0] = 1;
        }
        // getrusage(2) on FreeBSD counts memory in statistics clock ticks
        // of execution. The guest probe (stathz 127) saw ru_maxrss below
        // 16 MiB in 2 of 40 children that exited at once and in none of 40
        // that stayed on a CPU for 30 ms, so run for several ticks.
        #[cfg(target_os = "freebsd")]
        {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(50) {
                std::hint::black_box(&memory);
            }
        }
        std::hint::black_box(memory);
        return Ok(());
    }
    let cmd = child("child_usage", "allocate")?.spawn()?;
    let (status, u) = reap(cmd)?;
    assert!(status.success());
    for [sec, usec] in [u.user, u.system] {
        assert!(sec >= 0 && (0..1_000_000).contains(&usec));
    }
    assert!(
        (16 * 1024..1024 * 1024).contains(&u.maxrss),
        "{} KiB",
        u.maxrss
    );
    assert!(u.minflt > 0 && u.majflt >= 0);
    assert!(u.nvcsw >= 0 && u.nivcsw >= 0);
    Ok(())
}

#[test]
fn inherited_pipe_operand() -> io::Result<()> {
    use io::Write;
    if let Some(path) = std::env::var_os("PROCESS_STAGE") {
        assert_eq!(std::fs::read(path)?, b"\xff\0left");
        return Ok(());
    }
    let (reader, mut writer) = io::pipe()?;
    let name = format!("/dev/fd/{}", reader.as_raw_fd());
    // FreeBSD fd(4): /dev/fd/N beyond 2 exists only with fdescfs(4).
    // Without it the operand is a named pipe, mkfifo(2).
    let named = !cfg!(target_os = "freebsd") || std::path::Path::new(&name).exists();
    assert_eq!(bu_sys::descriptor_path(reader.as_raw_fd()).is_some(), named);
    let operand = bu_sys::inherit_pipe(reader)?;
    let path = operand.path().to_owned();
    if named {
        assert_eq!(path.as_os_str(), name.as_str());
    } else {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        assert!(std::fs::metadata(&path)?.file_type().is_fifo());
        let dir = std::fs::metadata(path.parent().unwrap())?;
        assert_eq!(dir.permissions().mode() & 0o7777, 0o700);
    }
    writer.write_all(b"\xff\0left")?;
    drop(writer);
    let mut cmd = child("inherited_pipe_operand", "")?;
    assert!(cmd.env("PROCESS_STAGE", &operand).status()?.success());
    drop(operand);
    // The bridge removes the name once the child opens it, before it
    // copies the bytes that the child has now read.
    if !named {
        assert!(!path.parent().unwrap().exists());
    }
    Ok(())
}

#[cfg(target_os = "freebsd")]
#[test]
fn failed_spawn_pipe_operand() -> io::Result<()> {
    let (reader, _writer) = io::pipe()?;
    let named = bu_sys::descriptor_path(reader.as_raw_fd()).is_none();
    let operand = bu_sys::inherit_pipe(reader)?;
    let dir = operand.path().parent().unwrap().to_owned();
    let err = Command::new(dir.join("missing-program"))
        .arg(&operand)
        .spawn()
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    drop(operand);
    if named {
        assert!(!dir.try_exists()?);
    }
    Ok(())
}

#[test]
fn unopened_pipe_operand() -> io::Result<()> {
    use io::Write;
    if std::env::var_os("PROCESS_STAGE").is_some() {
        return Ok(());
    }
    let (reader, mut writer) = io::pipe()?;
    let operand = bu_sys::inherit_pipe(reader)?;
    let path = operand.path().to_owned();
    assert!(child("unopened_pipe_operand", "exit")?.status()?.success());
    drop(operand);
    // A large write can mask deferred cleanup by waiting for the bridge.
    if !path.as_os_str().as_encoded_bytes().starts_with(b"/dev/fd/") {
        assert!(!path.parent().unwrap().try_exists()?);
    }
    // Once the child exits without opening the operand, the writer sees
    // EPIPE (the harness ignores SIGPIPE) instead of blocking on a full pipe.
    let err = writer.write_all(&vec![0; 1 << 20]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    Ok(())
}

#[test]
fn launch_descriptors() -> io::Result<()> {
    if let Ok(stage) = std::env::var("PROCESS_STAGE") {
        let mut action = Sigaction::default();
        sigaction(SIGHUP, None, Some(&mut action))?;
        assert_eq!(action.handler, SIG_IGN);
        let (fd, expected) = stage.split_once(',').unwrap();
        assert_eq!(
            launch::inherit(fd.parse().unwrap(), true).is_ok(),
            expected == "open"
        );
        return Ok(());
    }
    let mut cmd = child("launch_descriptors", "setup")?;
    // Keep the process-wide disposition out of the test harness.
    if std::env::var_os("HUP_SETUP").is_none() {
        cmd.env_remove("PROCESS_STAGE").env("HUP_SETUP", "1");
        assert!(cmd.status()?.success());
        return Ok(());
    }
    launch::ignore_hangup()?;
    let file = File::open("/dev/null")?;
    let fd = file.as_raw_fd();
    for (close, expected) in [(false, "open"), (true, "closed")] {
        launch::inherit(fd, close)?;
        assert!(child("launch_descriptors", &format!("{fd},{expected}"))?
            .status()?
            .success());
    }
    Ok(())
}

#[test]
fn monitor_terminal() -> io::Result<()> {
    extern "C" {
        fn tcgetpgrp(fd: i32) -> i32;
    }
    // Standard input is the private slave in both sessions.
    // SAFETY: tcgetpgrp(3) takes one integer. Std has no job control.
    let foreground = || unsafe { tcgetpgrp(0) };
    match std::env::var("PROCESS_STAGE").as_deref() {
        Ok("supervisor") => {
            let group = std::process::id() as i32;
            assert_eq!(foreground(), group);
            let initial = SignalSet::current()?;
            let mut cmd = child("monitor_terminal", "command")?;
            let restore = launch::monitor(&mut cmd, sigmask(SIGTERM), false)?;
            assert!(SignalSet::current()?.contains(Signal::TERM));
            let status = cmd.status()?;
            restore();
            assert!(status.success());
            assert_eq!(foreground(), group);
            assert_eq!(SignalSet::current()?, initial);
        }
        Ok("command") => {
            assert!(launch::group_leader()?);
            assert_eq!(foreground(), std::process::id() as i32);
            assert!(!SignalSet::current()?.contains(Signal::TERM));
        }
        _ => {
            let (_master, slave) = terminal_pair()?;
            let mut cmd = child("monitor_terminal", "supervisor")?;
            cmd.stdin(slave);
            launch::new_session(&mut cmd, true);
            assert!(cmd.status()?.success());
        }
    }
    Ok(())
}

#[test]
fn shell_descriptors() -> io::Result<()> {
    use bu_sys::shell;
    // Its inheritable numbers would reach the other tests' children.
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("shell_descriptors", "own")?.status()?.success());
        return Ok(());
    }
    let file = File::open("/dev/null")?;
    let high = shell::duplicate(file.as_raw_fd(), 70)?;
    assert!(high >= 70);
    assert_eq!(shell::access(high)?, (true, false));
    let reads = |fd: i32| {
        let script = format!("read line <&{fd}; test $? -eq 1");
        let mut sh = Command::new("/bin/bash");
        sh.args(["-c", &script]).stderr(std::process::Stdio::null());
        sh.status().map(|status| status.success())
    };
    // The duplicate closes on exec. A replaced number, even by itself, stays.
    let open_after_exec = |fd: i32| -> io::Result<bool> {
        let script = format!("{{ true <&{fd}; }} 2>/dev/null");
        Ok(Command::new("/bin/bash")
            .args(["-c", &script])
            .status()?
            .success())
    };
    assert!(!open_after_exec(high)?);
    shell::replace(high, high)?;
    assert!(open_after_exec(high)? && reads(high)?);
    let higher = shell::duplicate(high, high + 1)?;
    assert!(higher > high && !open_after_exec(higher)?);
    shell::replace(high, higher)?;
    assert!(open_after_exec(higher)?);
    shell::close(high);
    shell::close(higher);
    assert_eq!(
        shell::access(high).unwrap_err().raw_os_error(),
        Some(bu_sys::errno::EBADF)
    );
    Ok(())
}

#[test]
fn shell_opens() -> io::Result<()> {
    use bu_sys::{
        shell::{self, O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY},
        signal::{kill, sigaction, Sigaction, SIGUSR1},
    };
    use std::io::Write;
    // The test replaces a signal action and forks.
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("shell_opens", "own")?.status()?.success());
        return Ok(());
    }
    let directory = std::env::temp_dir().join(format!("bu-sys-opens-{}", std::process::id()));
    std::fs::create_dir(&directory)?;
    let path = |name: &str| {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::CString::new(directory.join(name).as_os_str().as_bytes()).unwrap()
    };
    let put = |flags, text: &[u8]| File::from(shell::open(&path("file"), flags)?).write_all(text);
    put(O_WRONLY | O_CREAT | O_EXCL, b"one")?;
    let again = put(O_WRONLY | O_CREAT | O_EXCL, b"").unwrap_err();
    assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    put(O_WRONLY | O_APPEND, b" two")?;
    assert_eq!(std::fs::read(directory.join("file"))?, b"one two");
    put(O_WRONLY | O_TRUNC, b"3")?;
    assert_eq!(std::fs::read(directory.join("file"))?, b"3");

    // A FIFO without a writer holds the open until the signal.
    assert!(Command::new("mkfifo")
        .arg(directory.join("fifo"))
        .status()?
        .success());
    sigaction(SIGUSR1, Some(&Sigaction::counted()), None)?;
    let shell::Fork::Parent(pid) = shell::fork()? else {
        let error = shell::open(&path("fifo"), O_RDONLY).unwrap_err();
        std::process::exit((error.kind() != io::ErrorKind::Interrupted).into());
    };
    let status = loop {
        kill(pid, SIGUSR1)?;
        if let Some((_, status)) = shell::wait(pid, false, false)? {
            break status;
        }
        std::thread::yield_now();
    };
    std::fs::remove_dir_all(&directory)?;
    assert!(status.success());
    Ok(())
}

#[test]
fn shell_groups() -> io::Result<()> {
    use bu_sys::{
        shell,
        signal::{kill, SIGCONT, SIGKILL, SIGSTOP},
    };
    use std::os::unix::process::ExitStatusExt;
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("shell_groups", "own")?.status()?.success());
        return Ok(());
    }
    let shell::Fork::Parent(pid) = shell::fork()? else {
        loop {
            std::thread::park();
        }
    };
    shell::set_group(pid, 0)?;
    assert_ne!(shell::own_group(), pid);
    let next = || shell::wait(pid, true, true).map(|found| found.unwrap().1);
    // A group that was not made would not get these.
    kill(-pid, SIGSTOP)?;
    assert_eq!(next()?.stopped_signal(), Some(SIGSTOP));
    kill(-pid, SIGCONT)?;
    let status = next()?;
    assert_eq!(
        (status.code(), status.signal(), status.stopped_signal()),
        (None, None, None)
    );
    kill(-pid, SIGKILL)?;
    assert_eq!(next()?.signal(), Some(SIGKILL));
    Ok(())
}

// Bash names each limit by a letter, so it checks our numbers.
#[test]
fn shell_limits() -> io::Result<()> {
    use bu_sys::shell::{limit, set_limit, Limit};
    let cases = [
        (Limit::Cpu, 't', 1),
        (Limit::FileSize, 'f', 1024),
        (Limit::Data, 'd', 1024),
        (Limit::Stack, 's', 1024),
        (Limit::Core, 'c', 1024),
        (Limit::Processes, 'u', 1),
        (Limit::Files, 'n', 1),
        (Limit::AddressSpace, 'v', 1024),
    ];
    if std::env::var_os("PROCESS_STAGE").is_none() {
        assert!(child("shell_limits", "limits")?.status()?.success());
        return Ok(());
    }
    for (index, (which, letter, unit)) in cases.into_iter().enumerate() {
        let [_, hard] = limit(which)?;
        let count = match which {
            Limit::Core => 0,
            // Above the processes this user may already run.
            Limit::Processes => 9005,
            Limit::Files => 206,
            Limit::Cpu => 1000,
            _ => (8 << 20) + index as u64,
        };
        let value = hard.map_or(count * unit, |hard| hard.min(count * unit));
        // macOS refuses these two below what it has already mapped, so there
        // the test only reads them.
        let mapped =
            cfg!(target_os = "macos") && matches!(which, Limit::Data | Limit::AddressSpace);
        let shown = match set_limit(which, [Some(value), hard]) {
            Ok(()) => {
                // macOS lowers a hard process limit to its own maximum.
                let [soft, now] = limit(which)?;
                assert_eq!(soft, Some(value));
                assert!(now == hard || cfg!(target_os = "macos") && now < hard);
                (value / unit).to_string()
            }
            Err(_) if mapped => match limit(which)?[0] {
                Some(soft) => (soft / unit).to_string(),
                None => "unlimited".into(),
            },
            Err(error) => panic!("{which:?}: {error}"),
        };
        let output = Command::new("/bin/bash")
            .args(["-c", &format!("ulimit -S -{letter}")])
            .output()?;
        assert_eq!(output.stdout.trim_ascii(), shown.as_bytes(), "{which:?}");
    }
    Ok(())
}
