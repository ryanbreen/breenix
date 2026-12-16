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
