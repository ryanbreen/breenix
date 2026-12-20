//! The integration test executable doubles as the prebuilt command.
use bu_case::json::Json;
use bu_sys::signal::{self, Signal, SignalSet};
use std::{
    env, fs,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::{self, Command},
};

fn probe() {
    let args: Vec<_> = env::args_os().collect();
    let open_rw = |path: &str| fs::File::options().read(true).write(true).open(path);
    match args[1].as_bytes() {
        b"linked" => {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&args[0]).unwrap().nlink(), 2);
        }
        #[cfg(target_os = "linux")]
        b"accounts" => {
            for path in ["/etc/passwd", "/etc/group"] {
                assert!(fs::File::open(path).is_ok());
            }
            assert!(fs::read_dir("/etc").is_err());
        }
        #[cfg(target_os = "linux")]
        b"procfs-open" => {
            // Read the process table and accounts. Writing either is refused.
            assert!(fs::read("/proc/self/status").is_ok());
            assert!(fs::read_dir("/proc").is_ok());
            assert!(fs::File::open("/etc/passwd").is_ok());
            for path in ["/proc/self/comm", "/etc/passwd"] {
                let denied = fs::File::options().write(true).open(path).unwrap_err();
                assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied, "{path}");
            }
            assert!(fs::read_dir("/etc").is_err());
        }
        #[cfg(target_os = "linux")]
        b"procfs-closed" => {
            for denied in [
                fs::read("/proc/self/status").unwrap_err(),
                fs::read_dir("/proc").unwrap_err(),
            ] {
                assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
            }
        }
        #[cfg(target_os = "linux")]
        b"helper" => {
            assert!(fs::File::open("/etc/passwd").is_err());
            assert!(Command::new(&args[2])
                .arg("child")
                .status()
                .unwrap()
                .success());
        }
        b"devices" => {
            // A detached session gets ENXIO for /dev/tty on both hosts.
            for path in ["/dev/null", "/dev/tty"] {
                match open_rw(path) {
                    Ok(_) => println!("{path} ok"),
                    Err(e) => println!("{path} {}", e.raw_os_error().unwrap()),
                }
            }
            assert_eq!(
                open_rw("/dev/zero").unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        b"bytes" => {
            assert_eq!(args[2].as_bytes(), b"a\xff");
            assert_eq!(env::var_os("VALUE").unwrap().as_bytes(), b"b\xfe");
            assert!(fs::write("../escaped", b"wrong").is_err());
            assert!(fs::write("outside", b"wrong").is_err());
            assert_eq!(
                fs::metadata(Path::new(&args[0]).with_file_name("alternate"))
                    .unwrap()
                    .len(),
                fs::metadata(&args[0]).unwrap().len()
            );
            assert_eq!(
                env::current_dir().unwrap(),
                Path::new(&env::var_os("HOME").unwrap())
            );
            assert_eq!(fs::read("data").unwrap(), b"\x80");
            fs::write("out", []).unwrap();
            io::stdout().write_all(b"\xff\0").unwrap();
            io::stderr().write_all(args[0].as_bytes()).unwrap();
            eprintln!(": bad");
            process::exit(7);
        }
        b"fixture" => {
            let name = std::ffi::OsStr::from_bytes(b"a\xff");
            io::stdout().write_all(&fs::read(name).unwrap()).unwrap();
        }
        b"create" => {
            // A successful probe must leave the name free for the command.
            fs::File::create_new(&args[2]).unwrap();
            io::stdout().write_all(args[3].as_bytes()).unwrap();
            eprintln!("shared diagnostic");
        }
        b"tty" => {
            use std::io::IsTerminal;
            assert!(io::stdin().is_terminal() && io::stdout().is_terminal());
            assert!(open_rw("/dev/tty").unwrap().is_terminal());
            print!("ready");
            io::stdout().flush().unwrap();
            let mut line = String::new();
            io::stdin().read_line(&mut line).unwrap();
            assert_eq!(line, "ok\n");
        }
        b"meter" => {
            assert_eq!(env::var("BTEST_STEP_LIMIT").unwrap(), "5");
            let mut seed = [0];
            io::stdin().read_exact(&mut seed).unwrap();
            assert_eq!(seed[0].count_ones(), 1);
            eprintln!("BTEST_STEPS=4");
            process::exit(1);
        }
        b"overflow" => io::stdout()
            .write_all(&vec![0; bu_case::MAX_OUTPUT + 1])
            .unwrap(),
        b"block" => loop {
            std::thread::park()
        },
        // Return normally when the signal is ignored or stays pending.
        b"raise" => {
            let number = args[2].to_str().unwrap().parse().unwrap();
            signal::kill(process::id() as i32, number).unwrap();
        }
        b"descendant" => {
            let mut child = Command::new(&args[0]).arg("block").spawn().unwrap();
            // Leaving both pipe writers open must not hold up the supervisor.
            assert!(child.try_wait().unwrap().is_none());
            process::exit(0);
        }
        _ => panic!("unexpected child"),
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    if env::args_os().nth(1).as_deref() == Some("child".as_ref()) {
        assert!(env::current_exe().unwrap().ends_with("echo"));
        println!("private helper");
        return;
    }
    if env::args_os()
        .next()
        .is_some_and(|a| Path::new(&a).ends_with("probe"))
    {
        return probe();
    }
    let dir = env::temp_dir().join(format!("breplay-test-{}", process::id()));
    fs::create_dir(&dir).unwrap();
    for name in ["golden", "fixtures", "inputs"] {
        fs::create_dir(dir.join(name)).unwrap();
    }
    let golden = |id: &str, out: &[u8], err: &[u8], status: &str| {
        for (ext, data) in [("out", out), ("err", err), ("status", status.as_bytes())] {
            fs::write(dir.join(format!("golden/{id}.{ext}")), data).unwrap();
        }
    };
    let root = dir.join("private");
    // Verify the probe artifact while retaining the suite's program identity.
    golden("linked", b"", b"", "0\n");
    fs::write(dir.join("manifest.json"),
        r#"{"format":1,"program":"clear","binary":"probe","cases":[{"id":"linked","source":"manual","argv":["linked"]}]}"#).unwrap();
    let staged = Command::new(env!("CARGO_BIN_EXE_breplay"))
        .args(["--package", "probe"])
        .args([env::current_exe().unwrap().as_path(), &dir, &root])
        .output()
        .unwrap();
    assert!(staged.status.success(), "{staged:?}");
    let Json::Object(summary) = Json::parse(std::str::from_utf8(&staged.stdout).unwrap()).unwrap()
    else {
        panic!("{staged:?}");
    };
    assert_eq!(summary["program"].to_string(), r#""clear""#);
    #[cfg(target_os = "linux")]
    {
        // Stand in for each command in the pinned image. The child has to
        // find the separate executable through PATH under the same rules.
        let source = dir.join("probe");
        fs::copy(env::current_exe().unwrap(), &source).unwrap();
        fs::copy(&source, dir.join("echo")).unwrap();
        // Linux counts the process limit per user ID across the host. More
        // threads than a case may have must not stop it from starting a child.
        let (_open, closed) = std::sync::mpsc::channel::<()>();
        let closed = std::sync::Arc::new(std::sync::Mutex::new(closed));
        for _ in 0..24 {
            let closed = closed.clone();
            std::thread::spawn(move || closed.lock().unwrap().recv());
        }
        for (program, args, expected) in [
            ("find", r#""helper","echo""#, "private helper\n"),
            ("id", r#""accounts""#, ""),
            ("ps", r#""procfs-open""#, ""),
            ("head", r#""procfs-closed""#, ""),
        ] {
            golden("access", expected.as_bytes(), b"", "0\n");
            fs::write(
                dir.join("manifest.json"),
                format!(r#"{{"format":1,"program":"{program}","binary":"probe","cases":[{{"id":"access","source":"manual","argv":[{args}]}}]}}"#),
            )
            .unwrap();
            let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
                .args([&source, &dir, &root])
                .output()
                .unwrap();
            assert!(result.status.success(), "{program}: {result:?}");
        }
        println!("ok private helper execution, scoped account reads, and read-only proc for process tools");
    }
    let run = |cases: &str, code: i32, counts: [u64; 3]| {
        fs::write(
            dir.join("manifest.json"),
            format!(r#"{{"format":1,"program":"probe","binary":"probe","cases":[{cases}]}}"#),
        )
        .unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
            .args([env::current_exe().unwrap().as_path(), &dir, &root])
            .arg("alternate")
            .output()
            .unwrap();
        let out = String::from_utf8(result.stdout).unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{out} {:?}",
            String::from_utf8(result.stderr)
        );
        let Json::Object(summary) = Json::parse(&out).unwrap() else {
            panic!("{out}")
        };
        for (key, n) in ["passed", "failed", "unsupported"].into_iter().zip(counts) {
            assert_eq!(summary[key].to_string(), n.to_string(), "{out}");
        }
        assert!(!root.exists());
        out
    };
    golden("devices", b"/dev/null ok\n/dev/tty 6\n", b"", "0\n");
    run(
        r#"{"id":"devices","source":"manual","argv":["devices"]}"#,
        0,
        [1, 0, 0],
    );
    println!("ok device opens in a detached session");
    // nohup ignores HUP, and a shell without job control ignores INT and
    // QUIT for a background command. Block TERM to cover the mask as well.
    let mut cases = Vec::new();
    for n in [1, 2, 3, 15] {
        golden(&format!("raise-{n}"), b"", b"", &format!("signal:{n}\n"));
        cases.push(format!(
            r#"{{"id":"raise-{n}","source":"manual","argv":["raise","{n}"]}}"#
        ));
    }
    fs::write(
        dir.join("manifest.json"),
        format!(
            r#"{{"format":1,"program":"probe","binary":"probe","cases":[{}]}}"#,
            cases.join(",")
        ),
    )
    .unwrap();
    let mut detached = Command::new(env!("CARGO_BIN_EXE_breplay"));
    detached.args([env::current_exe().unwrap().as_path(), &dir, &root]);
    // SAFETY: only signal system calls between fork and exec.
    unsafe {
        detached.pre_exec(|| {
            for n in [signal::SIGHUP, signal::SIGINT, signal::SIGQUIT] {
                signal::sigaction(n, Some(&signal::Sigaction::ignore()), None)?;
            }
            let mut blocked = SignalSet::default();
            blocked.insert(Signal::TERM);
            blocked.block().map(|_| ())
        });
    }
    let result = detached.output().unwrap();
    assert!(result.status.success(), "{result:?}");
    println!("ok cases do not inherit the launcher's ignored or blocked signals");
    // Probe the same volume independently. A representable byte name must
    // reach the command and compare against its golden on both invocations.
    let name = dir.join(std::ffi::OsStr::from_bytes(b"a\xff"));
    let accepts_bytes = fs::File::create_new(&name).is_ok();
    if accepts_bytes {
        fs::remove_file(name).unwrap();
    }
    let host = env::consts::OS;
    let variants = dir.join("hosts").join(host);
    fs::create_dir_all(&variants).unwrap();
    fs::write(
        dir.join("fixtures/taken.json"),
        r#"{"entries":[{"kind":"file","path":"taken"}]}"#,
    )
    .unwrap();
    for id in ["local", "native", "conflict", "missing-host"] {
        golden(id, b"shared", b"shared diagnostic\n", "0\n");
    }
    golden("diagnostic", b"shared", b"different diagnostic\n", "0\n");
    golden("host-diagnostic", b"\xff", b"different diagnostic\n", "0\n");
    fs::write(variants.join("local.out"), [0xff]).unwrap();
    fs::write(variants.join("diagnostic.out"), [0xff]).unwrap();
    fs::write(variants.join("host-diagnostic.err"), "shared diagnostic\n").unwrap();
    let other = if host == "macos" { "linux" } else { "macos" };
    fs::write(
        dir.join("hosts.tsv"),
        format!(
            "local\tstdout\t{host}\nlocal\tcreate\t1\n\
         native\tstdout\t{other}\nnative\tcreate\t1\nnative\trefused-name\t{host}\n\
         conflict\tcreate\t1\ndiagnostic\tstdout\t{host}\nmissing-host\tstdout\t{host}\n\
         host-diagnostic\tstderr\t{host}\n"
        ),
    )
    .unwrap();
    let out = run(
        r#"{"id":"local","source":"manual","argv":["create","log",{"hex":"ff"}]},
        {"id":"native","source":"manual","argv":["create",{"hex":"61ff"},"shared"]},
        {"id":"conflict","source":"manual","fixture":"taken","argv":["create","taken","shared"]},
        {"id":"diagnostic","source":"manual","argv":["create","log",{"hex":"ff"}]},
        {"id":"host-diagnostic","source":"manual","argv":["create","log",{"hex":"ff"}]},
        {"id":"missing-host","source":"manual","argv":["create","log","shared"]}"#,
        1,
        if accepts_bytes { [3, 3, 0] } else { [2, 3, 1] },
    );
    assert!(
        out.contains("expected.err") && out.contains("missing-host.out"),
        "{out}"
    );
    assert_eq!(out.contains("host lacks the facility"), !accepts_bytes);
    assert!(out.contains(r#"create \"taken\""#), "{out}");
    fs::remove_file(dir.join("hosts.tsv")).unwrap();
    println!("ok host stdout and stderr, shared diagnostics, and required output names");
    fs::write(
        dir.join("fixtures/bytes.json"),
        r#"{"entries":[{"kind":"file","path":{"hex":"61ff"},"hex":"ff"}]}"#,
    )
    .unwrap();
    fs::write(
        dir.join("fixtures/long.json"),
        format!(
            r#"{{"entries":[{{"kind":"file","path":"{}"}}]}}"#,
            "a".repeat(4096)
        ),
    )
    .unwrap();
    for id in ["one", "two", "long"] {
        golden(id, b"\xff", b"", "0\n");
    }
    // A refusal the suite does not declare is a failure, not a missing facility.
    let out = run(
        r#"{"id":"long","source":"manual","fixture":"long","argv":["fixture"]}"#,
        1,
        [0, 1, 0],
    );
    assert!(out.contains("does not declare it"), "{out}");
    fs::write(
        dir.join("hosts.tsv"),
        ["one", "two", "long"]
            .map(|id| format!("{id}\trefused-name\t{host}\n"))
            .concat(),
    )
    .unwrap();
    let counts = if accepts_bytes { [3, 0, 1] } else { [1, 0, 3] };
    let out = run(
        r#"{"id":"one","source":"manual","fixture":"bytes","argv":["fixture"]},
        {"id":"two","source":"manual","fixture":"bytes","argv":["fixture"]},
        {"id":"long","source":"manual","fixture":"long","argv":["fixture"]},
        {"id":"devices","source":"manual","argv":["devices"]}"#,
        0,
        counts,
    );
    assert_eq!(
        out.matches(r#""detail":"host lacks the facility""#).count() as u64,
        counts[2],
        "{out}"
    );
    println!("ok refused fixture names count as complete and preserve runnable cases");
    for id in ["declared", "here", "elsewhere", "unneeded", "named"] {
        golden(id, b"", b"", "0\n");
    }
    fs::write(
        dir.join("hosts.tsv"),
        format!("here\t{host}-unsupported\thost lacks the facility\n"),
    )
    .unwrap();
    let out = run(
        r#"{"id":"here","source":"manual","argv":["linked"]},
        {"id":"elsewhere","source":"manual","argv":["linked"]}"#,
        0,
        [1, 0, 1],
    );
    assert!(out.contains(r#""detail":"host lacks the facility""#));
    run(
        r#"{"id":"here","source":"manual","argv":["linked"]}"#,
        1,
        [0, 0, 1],
    );
    fs::write(
        dir.join("hosts.tsv"),
        format!(
            "declared\tunsupported\tconsole\nhere\t{host}-unsupported\tclock\n\
             elsewhere\t{other}-unsupported\tkeyboard\nunneeded\trun\tunprivileged\n"
        ),
    )
    .unwrap();
    let out = run(
        r#"{"id":"declared","source":"manual","argv":["linked"]},
        {"id":"here","source":"manual","argv":["linked"]},
        {"id":"elsewhere","source":"manual","argv":["linked"]},
        {"id":"unneeded","source":"manual","argv":["linked"],"env":{"BTEST_ROOT":"1"}},
        {"id":"named","source":"manual","argv":["linked"],"env":{"BTEST_ROOT":"1","BTEST_HOST_INITIAL":"a1.b"}}"#,
        1,
        [2, 0, 3],
    );
    for reason in ["console", "clock"] {
        assert!(out.contains(&format!(r#""detail":"{reason}""#)), "{out}");
    }
    for (rows, error) in [
        ("declared\tunsupported\tslow\n", "unknown reason"),
        (
            "declared\tunsupported\tclock\ndeclared\tunsupported\tclock\n",
            "more than one reason",
        ),
        ("declared\trun\tunprivileged\n", "invalid declaration"),
        // The fixture's own host name cannot be dropped silently.
        ("named\trun\tunprivileged\n", "invalid declaration"),
        ("unneeded\trun\tinherited-name\n", "invalid declaration"),
    ] {
        fs::write(dir.join("hosts.tsv"), rows).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
            .args([env::current_exe().unwrap().as_path(), &dir, &root])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        let message = String::from_utf8(result.stderr).unwrap();
        assert!(message.contains(error), "{message}");
    }
    fs::write(dir.join("hosts.tsv"), "named\trun\tinherited-name\n").unwrap();
    run(
        r#"{"id":"named","source":"manual","argv":["linked"],"env":{"BTEST_ROOT":"1","BTEST_HOST_INITIAL":"a1.b"}}"#,
        0,
        [1, 0, 0],
    );
    fs::remove_file(dir.join("hosts.tsv")).unwrap();
    println!("ok declared reasons, other hosts, and root suites without privileged calls");
    fs::write(
        dir.join("fixtures/data.json"),
        r#"{"entries":[{"path":"data","kind":"file","hex":"80"},{"path":"outside","kind":"symlink","target":"../escaped"}]}"#,
    )
    .unwrap();
    golden("raw", b"\xff\0", b"{prog}: bad\n", "7\n");
    fs::write(dir.join("golden/raw.tree"),"6f7574 file 0644 self:self 0 - - e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n").unwrap();
    let raw = r#"{"id":"raw","source":"manual","fixture":"data","argv":["bytes",{"hex":"61ff"}],"env":{"VALUE":{"hex":"62fe"}},"tree":["out"]}"#;
    fs::write(dir.join("inputs/seed.in"), [0]).unwrap();
    for i in 0..2 {
        golden(&format!("seed-{i}"), b"", b"", "1\n");
    }
    run(
        &format!(
            r#"{raw},{{"id":"seed","source":"manual","argv":["meter"],"fuzz":{{"seed":1,"mutation":"flip","status":1,"count":2,"steps":5,"memory":67108864}}}}"#
        ),
        0,
        [3, 0, 0],
    );
    println!("ok bytes, confinement, tree, and fuzz");
    let state = "3x12 500:5:bf:8a3b:0:3:1c:7f:15:4:0:1:0:11:13:1a:0:12:f:17:16:0:0:0\n";
    golden("term",format!("before {state}during {state}screen 3x12 cursor 1 6 visible true\n1|ready\nafter {state}").as_bytes(),b"","0\n");
    run(
        r#"{"id":"term","source":"manual","argv":["tty"],"steps":[{"resize":true,"rows":3,"cols":12},{"wait":"ready","row":1,"col":1},{"screen":true},{"send":"ok\r"},{"exit":true,"terminal_only":true}]}"#,
        0,
        [1, 0, 0],
    );
    println!("ok PTY handshake and settings");
    for id in ["timeout", "too-big", "group"] {
        golden(id, b"", b"", "0\n");
    }
    fs::write(dir.join("golden/raw.tree"), "wrong\n").unwrap();
    let out = run(
        &format!(
            r#"{raw},
        {{"id":"timeout","source":"manual","argv":["block"],"timeout_ms":100}},
        {{"id":"too-big","source":"manual","argv":["overflow"]}},
        {{"id":"group","source":"manual","argv":["descendant"],"timeout_ms":2000}},
        {{"id":"missing","source":"manual","argv":[]}}"#
        ),
        1,
        [1, 4, 0],
    );
    assert!(
        out.contains("timed out") && out.contains("1 MiB") && out.contains("expected.tree"),
        "{out}"
    );
    println!("ok deadline, descendant cleanup, overflow, missing golden, and tree mismatch");
    let reasons = run(
        r#"{"id":"root","source":"manual","argv":[],"env":{"BTEST_ROOT":"1"}},
        {"id":"keyboard","source":"manual","argv":[],"env":{"BTEST_KEYBOARD":"x"}},
        {"id":"console","source":"manual","argv":[],"env":{"BTEST_ROOT":"1","BTEST_VT":"1"}},
        {"id":"path","source":"manual","argv":["/var/lib/btest/work"]}"#,
        1,
        [0, 0, 4],
    );
    for reason in [
        "privileged",
        "keyboard",
        "console",
        "host lacks the facility",
    ] {
        assert!(
            reasons.contains(&format!(r#""detail":"{reason}""#)),
            "{reasons}"
        );
    }
    println!("ok unsupported-only suite exits nonzero");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("keep"), b"existing").unwrap();
    let refused = Command::new(env!("CARGO_BIN_EXE_breplay"))
        .args([env::current_exe().unwrap().as_path(), &dir, &root])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(fs::read(root.join("keep")).unwrap(), b"existing");
    println!("ok existing work root refused");
    fs::remove_dir_all(dir).unwrap();
}
