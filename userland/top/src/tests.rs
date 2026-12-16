use super::*;
use bu_proc::Proc;
use std::fs;

fn options(args: &[&[u8]]) -> Options {
    parse(args).unwrap()
}

#[test]
fn linux_errors() {
    for (id, value) in [
        ("delay", "-dxyz"),
        ("iterations", "-n0"),
        ("pid", "-pbad"),
        ("sort", "-oBAD"),
        (
            "limit",
            "-p1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21",
        ),
    ] {
        let error = parse(&[b"-b", value.as_bytes()]).err().unwrap();
        assert_eq!(
            [b"{prog}: ".as_slice(), &error, b"\n"].concat(),
            fs::read(format!("suite/golden/{id}.err")).unwrap()
        );
    }
    assert_eq!(
        parse(&[b"-o\xff"]).err().unwrap(),
        b"unrecognized field name '\xff'"
    );
}

#[test]
fn combined_options() {
    for flag in [b"--batch-mode".as_slice(), b"--batch"] {
        let long = options(&[flag, b"--iter=1"]);
        assert!(long.batch);
        assert_eq!(long.frames, Some(1));
    }
    let o = options(&[
        b"-bHn2",
        b"--delay=.25",
        b"-p0,9",
        b"--pid",
        b"7",
        b"-o",
        b"-%MEM",
    ]);
    assert!(o.batch && o.threads);
    assert_eq!(o.frames, Some(2));
    assert_eq!(o.delay.as_millis(), 250);
    assert_eq!(o.pids, [std::process::id(), 9, 7]);
}

fn fixture(name: &str) -> Proc {
    let root = std::env::temp_dir().join(format!("top-{}-{name}", std::process::id()));
    let p = Proc::new(root);
    let dir = p.procfs();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("meminfo"),"MemTotal: 4000 kB\nMemFree: 500 kB\nMemAvailable: 1000 kB\nBuffers: 100 kB\nCached: 200 kB\nSReclaimable: 10 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n").unwrap();
    fs::write(dir.join("uptime"), "600.00 20.00\n").unwrap();
    fs::write(dir.join("loadavg"), "1.25 0.50 0.25 1/2 9\n").unwrap();
    sample(&p, 0, 1);
    p
}
fn sample(p: &Proc, step: u32, start: u32) {
    fs::write(p.procfs().join("stat"),format!("cpu {} 0 20 {} 0 0 0 0 10 0\ncpu0 {} 0 10 50 0 0 0 0 0 0\ncpu1 40 0 10 {} 0 0 0 0 0 0\nctxt 100\n",80+50*step,100+150*step,40+50*step,50+150*step)).unwrap();
    for (pid, tid, ticks, rss) in [(7, 7, 10 + 40 * step, 10), (7, 8, 5, 10), (9, 9, 20, 100)] {
        let dir = p.process(pid);
        let task = dir.join(format!("task/{tid}"));
        fs::create_dir_all(&task).unwrap();
        let stat=format!("{tid} (worker {tid}) S 1 1 1 0 0 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 {start} 1048576 {rss}\n");
        fs::write(task.join("stat"), &stat).unwrap();
        if pid == tid {
            fs::write(dir.join("stat"), stat).unwrap();
            fs::write(dir.join("cmdline"), b"run\0\xff\x1b[2J\n\0").unwrap();
            fs::write(dir.join("status"), "Name:\tw\nPid:\t7\nUid:\t12 34 34 34\n").unwrap();
        }
    }
}
#[test]
fn deltas_sort_and_reuse() {
    let p = fixture("deltas");
    let mut o = options(&[b"-o", "-%MEM".as_bytes()]);
    let mut history = History::default();
    let mut f = history.read(&p, &o).unwrap();
    assert_eq!(
        f.lines(&o, 160)
            .last()
            .unwrap()
            .trim_ascii_start()
            .split(|b| *b == 32)
            .next()
            .unwrap(),
        b"9"
    );
    sample(&p, 1, 1);
    f = history.read(&p, &o).unwrap();
    o.key(b'P');
    let lines = f.lines(&o, 160);
    assert!(lines[2].windows(7).any(|s| s == b"25.0 us"));
    assert!(lines[lines.len() - 2].windows(4).any(|s| s == b"40.0"));
    o.key(b'M');
    assert!(f.lines(&o, 160).last().unwrap().ends_with(b"worker 7"));
    sample(&p, 2, 60100);
    let mut f = history.read(&p, &o).unwrap();
    assert!(f
        .lines(&o, 160)
        .last()
        .unwrap()
        .windows(4)
        .any(|s| s == b"90.0"));
    assert!(!f.lines(&o, 160).concat().windows(4).any(|s| s == b"40.0"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}
#[test]
fn thread_group_and_bytes() {
    let p = fixture("threads");
    let mut o = options(&[b"-H", b"-p7"]);
    o.key(b'1');
    o.key(b'c');
    let mut f = History::default().read(&p, &o).unwrap();
    let lines = f.lines(&o, 160);
    assert!(lines[1].starts_with(b"Threads:") && lines[3].starts_with(b"%Cpu1"));
    let rows = &lines[lines.len() - 2..];
    assert_eq!(rows[0].trim_ascii_start()[0], b'7');
    assert_eq!(rows[1].trim_ascii_start()[0], b'8');
    assert!(rows
        .iter()
        .all(|r| r.contains(&255) && !r.contains(&27) && !r.contains(&10)));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}
#[test]
fn renice_cancel_and_default_target() {
    let mut o = options(&[]);
    o.first = Some(99);
    for b in b"r\n\n" {
        assert_eq!(o.key(*b), None);
    }
    for b in b"k-1\nTERM" {
        o.key(*b);
    }
    assert_eq!(o.key(b'\n'), Some(Action::Kill(99, b"TERM".to_vec())));
}
#[test]
fn prompt_actions() {
    let mut o = options(&[]);
    assert_eq!(o.key(b'k'), None);
    assert!(o.prompt().is_some());
    for b in b"42\n" {
        o.key(*b);
    }
    assert_eq!(o.key(b'\n'), Some(Action::Kill(42, Vec::new())));
    for b in b"r7\n-1" {
        o.key(*b);
    }
    assert_eq!(o.key(b'\n'), Some(Action::Nice(7, -1)));
    for b in b"k0\n9\n" {
        assert_eq!(o.key(*b), None);
    }
    assert_eq!(o.key(b'q'), Some(Action::Quit));
    o.monitor_pid = Some(73);
    for b in b"k0\n9" {
        o.key(*b);
    }
    assert_eq!(o.key(b'\n'), Some(Action::Kill(73, b"9".to_vec())));
}

#[test]
fn first_frame_uses_recent_activity() {
    let p = fixture("first");
    let o = options(&[]);
    let mut history = History::start(&p, &o, |delay| {
        assert_eq!(delay, 200_000_000);
        sample(&p, 1, 1);
        Ok(())
    })
    .unwrap();
    let lines = history.read(&p, &o).unwrap().lines(&o, 160);
    assert!(lines[2].windows(7).any(|s| s == b"25.0 us"));
    assert!(lines[7].windows(4).any(|s| s == b"40.0"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn large_memory_and_fifo_keep_columns_aligned() {
    let p = fixture("wide");
    let dir = p.process(7);
    fs::write(
        dir.join("stat"),
        "7 (big) R 1 1 1 0 0 0 0 0 0 0 10 0 0 0 -100 0 1 0 1 12884901888 602931\n",
    )
    .unwrap();
    fs::write(dir.join("statm"), "3145728 602931 262144\n").unwrap();
    fs::write(p.procfs().join("meminfo"), "MemTotal: 8000000 kB\n").unwrap();
    let o = options(&[b"-p7"]);
    let lines = History::default().read(&p, &o).unwrap().lines(&o, 160);
    let row = std::str::from_utf8(&lines[7]).unwrap();
    assert_eq!(&row[17..48], " rt   0   12.0g   2.3g   1.0g R");
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn sort_by_proc_fields_and_distinguish_unavailable_data() {
    let p = fixture("fields");
    fs::write(
        p.process(9).join("stat"),
        "9 (worker 9) S 1 9 9 4 9 0 42 0 6 0 20 0 0 0 20 0 3 0 1 1048576 100\n",
    )
    .unwrap();
    fs::write(
        p.process(9).join("status"),
        "Uid:\t99 34 34 34\nGid:\t1 2 3 4\n",
    )
    .unwrap();
    let etc = p.procfs().parent().unwrap().join("etc");
    fs::create_dir_all(&etc).unwrap();
    fs::write(etc.join("group"), "staff:x:2:\n").unwrap();
    for field in [
        "GROUP", "nTH", "PGRP", "SID", "TTY", "nMin", "nMaj", "GID", "RUID",
    ] {
        let o = options(&[b"-o", field.as_bytes()]);
        let mut frame = History::default().read(&p, &o).unwrap();
        frame.lines(&o, 160);
        assert_eq!(frame.first(), Some(9), "{field}");
    }
    assert_eq!(
        parse(&[b"-onsIPC"]).err().unwrap(),
        b"unsupported field name 'nsIPC'"
    );
    assert_eq!(
        parse(&[b"-oNLWP"]).err().unwrap(),
        b"unrecognized field name 'NLWP'"
    );
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn wave_options_and_keys() {
    let p = fixture("wave");
    let mut o = options(&[b"-bc1Si".as_slice(), b"-Eg", b"-em", b"-U12", b"-w120"]);
    let mut h = History::start(&p, &o, |_| {
        sample(&p, 1, 1);
        Ok(())
    })
    .unwrap();
    let mut f = h.read(&p, &o).unwrap();
    let lines = f.lines(&o, 120);
    assert_eq!(lines.len(), 9);
    assert!(lines[4].starts_with(b"GiB Mem"));
    assert!(lines[8].windows(4).any(|s| s == b"1.0m") && lines[8].contains(&255));
    for key in b"ic1NR" {
        o.key(*key);
    }
    assert!(f.lines(&o, 120)[7].ends_with(b"worker 7"));
    for user in [b"-u12".as_slice(), b"-U!12", b"-u!34"] {
        let o = options(&[user]);
        assert_eq!(
            History::default()
                .read(&p, &o)
                .unwrap()
                .lines(&o, 120)
                .len(),
            7
        );
    }
    let mut secure = options(&[b"-s".as_slice()]);
    for key in b"krds" {
        secure.key(*key);
        assert!(secure.prompt().is_none());
    }
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn reference_diagnostics() {
    for (id, args) in [
        ("short", &[b"-Z".as_slice()][..]),
        ("long", &[b"--foo".as_slice()][..]),
        ("operand", &[b"-b".as_slice(), b"x"][..]),
        ("missing", &[b"-b".as_slice(), b"-n"][..]),
        ("negative", &[b"-d".as_slice(), b"-1"][..]),
        ("empty", &[b"-p".as_slice(), b""][..]),
        ("lower", &[b"-opid".as_slice()][..]),
        ("secure", &[b"-bsd0".as_slice()][..]),
        ("conflict", &[b"-p1".as_slice(), b"-u0"][..]),
    ] {
        let e = parse(args).err().unwrap();
        assert_eq!(
            [b"{prog}: ".as_slice(), &e, b"\n"].concat(),
            fs::read(format!("suite/golden/{id}.err")).unwrap(),
            "{id}"
        );
    }
}

#[test]
fn interactive_task_navigation() {
    let p = fixture("keys");
    fs::write(
        p.process(9).join("stat"),
        "9 (child) S 7 1 1 0 0 0 0 0 0 0 20 0 150 0 20 0 1 0 1 1048576 100\n",
    )
    .unwrap();
    let mut o = options(&[b"-o%CUU", b"-S"]);
    let mut f = History::default().read(&p, &o).unwrap();
    assert!(f.interactive_lines(&mut o, 120)[7]
        .windows(7)
        .any(|s| s == b"0:01.70"));
    o.key(b'V');
    let lines = f.interactive_lines(&mut o, 120);
    assert!(lines[7].ends_with(b"worker 7") && lines[8].ends_with(b"  `- child"));
    o.key(b'V');
    for b in b"Lworker\n" {
        o.key(*b);
    }
    assert_eq!(f.interactive_lines(&mut o, 120).len(), 8);
    assert_eq!(f.first(), Some(7));
    for b in b"\x1b[HoPID=9\n" {
        o.key(*b);
    }
    assert_eq!(f.interactive_lines(&mut o, 120).len(), 8);
    assert_eq!(f.first(), Some(9));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn field_selection_and_width() {
    let p = fixture("columns");
    let mut o = options(&[]);
    let mut frame = History::default().read(&p, &o).unwrap();
    assert!(frame.lines(&o, 60)[6].ends_with(b"%CPU"));
    // top(1) section 3b: space and d both toggle the selected field.
    for b in b"f dq" {
        o.key(*b);
    }
    assert!(frame.lines(&o, 150)[6].starts_with(b"    PID USER"));
    for b in b"fdq" {
        o.key(*b);
    }
    let lines = frame.lines(&o, 150);
    assert!(lines[6].starts_with(b"USER"));
    assert!(lines[7].starts_with(b"34"));
    assert_eq!(options(&[b"-w120"]).dimensions(30, 90), (30, 90));
    assert_eq!(options(&[b"-b"]).dimensions(30, 150).1, 150);
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn changed_selection_restarts_sampling() {
    let p = fixture("selection");
    for (args, keys) in [
        (b"-p7".as_slice(), b"=".as_slice()),
        (b"-u12", b"u34\n"),
        (b"-b", b"H"),
    ] {
        let mut o = options(&[args]);
        sample(&p, 0, 1);
        let mut h = History::default();
        h.read(&p, &o).unwrap();
        let action = keys.iter().find_map(|&key| o.key(key));
        assert_eq!(action, Some(Action::Resample));
        h.resample(&p, &o, |_| {
            sample(&p, 1, 1);
            Ok(())
        })
        .unwrap();
        let lines = h.read(&p, &o).unwrap().lines(&o, 120);
        assert_eq!(lines[7][49..54].trim_ascii(), b"40.0");
        assert_eq!(lines[8][49..54].trim_ascii(), b"0.0");
    }
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn ordered_filters_compare_displayed_numbers() {
    for (query, field, expected) in [
        ("PID>9", "10", true),
        ("RES>5000", "13356", true),
        ("VIRT<9000", "63084", false),
        ("%CPU>3.0", "100.0", true),
        ("!NI<-2", "-10", false),
        ("RES>9000", "12.0m", true),
        ("ioW>9000000", "507.8m", true),
        ("nMin<3000", "21k", false),
        ("TIME+>9:00.00", "10:00.00", true),
        ("PID=1", "10", true),
    ] {
        for exact in [false, true] {
            let p = Predicate::parse(query.as_bytes(), exact).unwrap();
            assert_eq!(p.accepts(field.as_bytes()), expected, "{query}");
        }
    }
}

#[test]
fn missed_locate_keeps_view() {
    let p = fixture("miss");
    let mut o = options(&[b"-oPID"]);
    let mut f = History::default().read(&p, &o).unwrap();
    for keys in [b"Lmissing\n".as_slice(), b"Lworker 7\n&"] {
        for &key in &keys[..keys.len() - 1] {
            o.key(key);
        }
        let before = f.interactive_lines(&mut o, 120);
        o.key(*keys.last().unwrap());
        let after = f.interactive_lines(&mut o, 120);
        assert_eq!(after.len(), before.len());
        assert_eq!(after[7..], before[7..]);
        assert!(after[5].ends_with(b"not found"));
    }
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

fn keys(o: &mut Options, raw: &[u8]) {
    for &b in raw {
        o.key(b);
    }
}

#[test]
fn rest_linux_arguments() {
    let mut failures = Vec::new();
    for (id, args) in [
        ("dirty", &[b"-onDRT".as_slice(), b"-n0"][..]),
        ("eq", &[b"-n=1".as_slice(), b"-oBAD"][..]),
        (
            "spaced",
            &[b"--iterations".as_slice(), b"=", b"1", b"-oBAD"][..],
        ),
    ] {
        let error = parse(args).err().unwrap();
        if [b"{prog}: ".as_slice(), &error, b"\n"].concat()
            != fs::read(format!("suite/golden/{id}.err")).unwrap()
        {
            failures.push(id);
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn rest_sort_measurements() {
    let p = fixture("measurements");
    for (pid, n) in [(7, 1), (9, 2)] {
        let dir = p.process(pid);
        let stat = fs::read_to_string(dir.join("stat")).unwrap();
        fs::write(
            dir.join("stat"),
            format!("{}{} {n}\n", stat.trim_end(), " 0".repeat(16)),
        )
        .unwrap();
        fs::write(dir.join("statm"), format!("100 20 3 1 0 {n} 0\n")).unwrap();
        fs::write(
            dir.join("io"),
            format!("read_bytes: {n}\nsyscr: {n}\nwrite_bytes: {n}\nsyscw: {n}\n"),
        )
        .unwrap();
        let records = [
            "rw-p 0 00:00 0 [heap]",
            "r-xp 0 00:01 1 /app",
            "rw-s 0 00:00 0",
        ];
        let mut smaps = String::new();
        for (i, desc) in records.iter().enumerate() {
            let anon = if i == 1 { 0 } else { n };
            smaps.push_str(&format!(
                "{:x}000-{:x}000 {desc}\nRss: {n} kB\nPss: {n} kB\nAnonymous: {anon} kB\n\
                 Swap: {n} kB\nPrivate_Clean: {n} kB\nPrivate_Dirty: 0 kB\n",
                i + 1,
                i + 2
            ));
        }
        fs::write(dir.join("smaps"), smaps).unwrap();
    }
    let mut failures = Vec::new();
    for name in [
        "CLS", "DATA", "SWAP", "USED", "RSan", "RSfd", "RSsh", "PSan", "PSfd", "PSsh", "RSS",
        "PSS", "USS", "ioR", "ioW", "ioRop", "ioWop",
    ] {
        for (sign, first) in [("+", 9), ("-", 7)] {
            let Ok(o) = parse(&[b"-o", format!("{sign}{name}").as_bytes()]) else {
                failures.push(name);
                continue;
            };
            let mut f = History::default().read(&p, &o).unwrap();
            f.lines(&o, 120);
            if f.first() != Some(first) {
                failures.push(name);
            }
        }
    }
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn rest_fields_move_and_filter() {
    let p = fixture("move");
    let mut o = options(&[]);
    let mut f = History::default().read(&p, &o).unwrap();
    keys(&mut o, b"f\x1b[C\x1b[B\nq");
    assert!(f.lines(&o, 100)[6].starts_with(b"USER"));
    keys(&mut o, b"f");
    let menu = o.field_menu();
    let pos = menu
        .iter()
        .position(|line| line.split(u8::is_ascii_whitespace).any(|s| s == b"PPID"))
        .unwrap()
        - 1;
    keys(&mut o, &b"\x1b[B".repeat(pos));
    keys(&mut o, b"d\x1b[C\x1b[H\nqoPPID=2\n");
    let lines = f.lines(&o, 100);
    assert!(lines[6].trim_ascii_start().starts_with(b"PPID"));
    assert_eq!(lines.len(), 7);
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn rest_windows_keep_independent_settings() {
    let p = fixture("windows");
    let mut o = options(&[]);
    let mut f = History::default().read(&p, &o).unwrap();
    keys(&mut o, b"AaGJobs\nN");
    let lines = f.interactive_lines(&mut o, 110);
    assert!(lines.iter().any(|s| s.windows(4).any(|t| t == b"Jobs")));
    assert!(lines.len() >= 18);
    keys(&mut o, b"-wA");
    assert!(f.interactive_lines(&mut o, 110)[6].starts_with(b"    PID USER"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn rest_palette_and_cpu() {
    let p = fixture("palette");
    let mut o = options(&[]);
    let mut f = History::default().read(&p, &o).unwrap();
    keys(&mut o, b"zZT1\n!");
    let lines = f.interactive_lines(&mut o, 110);
    assert!(lines[2].windows(3).any(|s| s == b"0-1"));
    assert!(lines.last().unwrap().starts_with(b"\x1b[31m"));
    keys(&mut o, b"ZT4q4");
    let lines = f.interactive_lines(&mut o, 110);
    assert!(lines[2].windows(5).any(|s| s == b"%Cpu1"));
    assert!(lines.last().unwrap().starts_with(b"\x1b[31m"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn rest_panels_follow_selection() {
    let p = fixture("panels");
    fs::write(p.process(7).join("environ"), b"K=\xff\0").unwrap();
    let mut o = options(&[b"-oPID"]);
    let mut f = History::default().read(&p, &o).unwrap();
    keys(&mut o, b"\x1b[B\x0e");
    let lines = f.interactive_lines(&mut o, 100);
    assert!(lines.last().unwrap().windows(3).any(|s| s == b"K=\xff"));
    keys(&mut o, b"\x0eY7\n");
    assert!(f.interactive_lines(&mut o, 100)[0].starts_with(b"Inspect"));
    keys(&mut o, b"\n/Uid\n");
    let inspect = f.screen(&mut o, 100, 24);
    assert!(inspect[2].starts_with(b"Uid:"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn rest_write_configuration() {
    let mut o = options(&[]);
    let p = fixture("config");
    let procdir = p.procfs();
    let etc = procdir.parent().unwrap();
    let path = Some(etc.join("toprc-personal"));
    o.path = path.clone();
    keys(&mut o, b"Ag3\nc1SiGMem\xff\nOPID>5\n");
    assert!(o.key(b'W').is_some());
    o.save().unwrap();
    let loaded = Options::load(&[b"-c1Si"], path.clone(), etc, false).unwrap();
    assert!(loaded.alternate && loaded.current == 2 && loaded.name == b"Mem\xff");
    assert!(!loaded.args && !loaded.cores && !loaded.active && !loaded.cumulative);
    assert_eq!(loaded.predicates[0].raw(), b"PID>5");
    fs::write(etc.join("toprc"), b"s\n1.2\n").unwrap();
    let clean = Options::load(&[b"-A"], path, etc, false).unwrap();
    assert!(clean.secure && !clean.alternate && clean.delay.as_millis() == 1200);
    fs::remove_dir_all(etc).unwrap();
}

#[test]
fn rest_physical_and_mixed_cores() {
    let p = fixture("topology");
    fs::write(p.procfs().join("cpuinfo"),b"processor : 0\nphysical id : 0\ncore id : 3\n\nprocessor : 1\nphysical id : 0\ncore id : 3\n\nprocessor : 2\nphysical id : 0\ncore id : 4\n").unwrap();
    fs::write(p.procfs().join("stat"),b"cpu 20 0 0 10 0 0 0 0\ncpu0 10 0 0 0 0 0 0 0\ncpu1 0 0 0 10 0 0 0 0\ncpu2 10 0 0 0 0 0 0 0\n").unwrap();
    let mut o = options(&[b"-1"]);
    let mut frame = History::default().read(&p, &o).unwrap();
    o.key(b'^');
    let grouped = frame.interactive_lines(&mut o, 100);
    assert!(grouped[2].windows(7).any(|s| s == b"50.0 us") && grouped[4].starts_with(b"MiB"));
    keys(&mut o, b"^555");
    let mixed = frame.interactive_lines(&mut o, 100);
    assert!(mixed[2].starts_with(b"%CpE2") && mixed[3].starts_with(b"MiB"));
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn panel_tabs_keep_argument_and_variable_boundaries() {
    let p = fixture("elements");
    fs::write(p.process(9).join("environ"), b"ONE=two words\0TWO=\xff\0").unwrap();
    fs::write(p.process(9).join("cmdline"), b"one two\0three\0").unwrap();
    let mut o = options(&[b"-oPID"]);
    let mut f = History::default().read(&p, &o).unwrap();
    for (key, first, next) in [
        (14, b"ONE=two words".as_slice(), b"TWO=\xff".as_slice()),
        (11, b"one two", b"three"),
    ] {
        o.key(key);
        let lines = f.screen(&mut o, 80, 24);
        assert!(lines
            .iter()
            .any(|l| l.windows(first.len()).any(|s| s == first)));
        o.key(b'\t');
        let lines = f.screen(&mut o, 80, 24);
        assert!(lines
            .last()
            .unwrap()
            .starts_with(&[b"\x1b[7m".as_slice(), next].concat()));
    }
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn commented_restrictions_apply_to_unprivileged_users() {
    let p = fixture("restrictions");
    let dir = p.procfs();
    let etc = dir.parent().unwrap();
    fs::write(
        etc.join("toprc"),
        b"s    # secure mode switch\n5.0  # delay in seconds\n",
    )
    .unwrap();
    let mut o = Options::load(&[], None, etc, false).unwrap();
    assert!(o.secure);
    assert_eq!(o.delay, Duration::from_secs(5));
    o.key(b'k');
    assert!(o.prompt().is_none());
    assert_eq!(
        Options::load(&[b"-d1"], None, etc, false).err().unwrap(),
        br#"-d disallowed in "secure" mode"#
    );
    assert!(!Options::load(&[b"-d1"], None, etc, true).unwrap().secure);
    fs::remove_dir_all(etc).unwrap();
}

#[test]
fn bad_inspect_lines_do_not_discard_settings_or_other_entries() {
    let p = fixture("entries");
    let dir = p.procfs();
    let etc = dir.parent().unwrap();
    let path = etc.join("topdefaultrc");
    let mut saved = options(&[b"-d2"]);
    saved.path = Some(path.clone());
    saved.save().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend(b"pipe\tonlyname\ngarbage\npipe\tA\techo\tx\nfile\tB\t/proc/%d/io\n");
    fs::write(&path, bytes).unwrap();
    let o = Options::load(&[b"-b"], None, etc, false).unwrap();
    assert_eq!(o.delay, Duration::from_secs(2));
    assert_eq!(
        o.entries,
        [b"pipe\tA\techo\tx".as_slice(), b"file\tB\t/proc/%d/io"]
    );
    fs::write(&path, b"Breenix top 1\nbad settings\n").unwrap();
    let error = Options::load(&[], None, etc, false).err().unwrap();
    assert!(error.ends_with(path.as_os_str().as_encoded_bytes()));
    fs::remove_dir_all(etc).unwrap();
}

#[test]
fn saved_styles_stay_interactive() {
    let p = fixture("batch-styles");
    let dir = p.procfs();
    let etc = dir.parent().unwrap();
    let stat = p.process(7).join("stat");
    let running = fs::read_to_string(&stat).unwrap().replace(") S ", ") R ");
    fs::write(stat, running).unwrap();
    let mut o = options(&[]);
    o.path = Some(etc.join("settings"));
    keys(&mut o, b"zxybAazxyb");
    o.save().unwrap();
    let mut f = History::default().read(&p, &o).unwrap();
    let batch = Options::load(&[b"-bn1"], o.path.clone(), etc, false).unwrap();
    assert!(!f.lines(&batch, 120).concat().contains(&27));
    let live = Options::load(&[], o.path, etc, false).unwrap();
    assert!(f.lines(&live, 120).concat().contains(&27));
    fs::remove_dir_all(etc).unwrap();
}

#[test]
fn filters_apply_only_while_the_column_is_in_view() {
    let p = fixture("visible-filter");
    let mut o = options(&[]);
    let mut f = History::default().read(&p, &o).unwrap();
    keys(&mut o, b"oPPID=99999\n");
    assert_eq!(f.lines(&o, 120).len(), 9);
    keys(&mut o, b"oPID=99999\n");
    assert_eq!(f.lines(&o, 120).len(), 7);
    keys(&mut o, b"\x1b[C");
    assert_eq!(f.lines(&o, 120).len(), 9);
    keys(&mut o, b"\x1b[D");
    assert_eq!(f.lines(&o, 120).len(), 7);
    fs::remove_dir_all(p.procfs().parent().unwrap()).unwrap();
}

#[test]
fn large_io_and_fault_counters_keep_their_magnitude() {
    let o = options(&[]);
    for (name, n, expected) in [
        ("ioW", 532_480_000, "507.8m"),
        ("ioR", 5_324_800, "5.1m"),
        ("ioWop", 130_000, "127k"),
        ("ioRop", 999, "999"),
        ("nMin", 21_232, "21k"),
        ("nMaj", u64::MAX as i128, "16e"),
    ] {
        assert_eq!(
            fields::Value::Number(n).format(name, 6, &o, 0, 1),
            expected.as_bytes(),
            "{name}"
        );
    }
}
