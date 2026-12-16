use super::*;
use std::fs;

#[test]
fn snapshot() {
    let root = std::env::temp_dir().join(format!("ps-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let proc = bu_proc::Proc::new(&root);
    for (pid, parent, name, uid, ticks) in [
        (1, 0, "init", 0, 0),
        (2, 1, "parent", 2, 200),
        (3, 2, "leaf", 2, 1000),
        (4, 2, "peer", 3, 90),
    ] {
        let dir = proc.process(pid);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("stat"),
            format!(
                "{pid} ({name}) S {parent} 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 100 10240 2"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("status"),
            format!("Uid:\t{uid} {uid} {uid} {uid}\nGid:\t1 1 1 1\n"),
        )
        .unwrap();
        fs::write(dir.join("cmdline"), b"program\0\x1b\n\xff\0").unwrap();
    }
    // Breenix allocates thread IDs independently of process IDs.
    for (pid, tid, name, ticks) in [
        (2, 7, "launcher_main", 200),
        (3, 3, "launcher_main", 100),
        (3, 9, "worker", 200),
    ] {
        let dir = proc.process(pid).join(format!("task/{tid}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("stat"),
            format!("{tid} ({name}) S 2 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 2 0 100 10240 2"),
        )
        .unwrap();
    }
    let run = |args: &[&str]| {
        let mut out = Vec::new();
        execute(
            &proc,
            3,
            args.iter().map(|a| a.as_bytes()).collect(),
            None,
            &mut out,
        )
        .unwrap();
        out
    };
    fs::write(root.join("proc/uptime"), "21.00 0.00\n").unwrap();
    fs::write(root.join("proc/meminfo"), "MemTotal: 800 kB\n").unwrap();
    assert_eq!(
        run(&["-eo", "pid,ppid,user,%cpu,%mem,etime,comm", "--sort=-%cpu"])
            .split(|&x| x == b'\n')
            .nth(1)
            .unwrap(),
        b"      3       2 2        50.0  1.0       00:20 leaf"
    );
    assert_eq!(
        run(&["-u2", "--forest", "-o", "comm="]),
        b"parent\n \\_ leaf\n"
    );
    assert_eq!(run(&["-p3", "-oargs="]), b"program ..\xff\n");
    assert!(run(&["aux"]).starts_with(b"USER         PID %CPU %MEM"));
    assert!(run(&["-ef"]).ends_with(b"program ..\xff\n"));
    assert_eq!(
        run(&["axk-pid", "--headers", "--rows=3", "-o", "comm"]),
        b"COMMAND\npeer\nleaf\nCOMMAND\nparent\ninit\n"
    );
    assert_eq!(run(&["-p2,3", "-H", "-o", "comm="]), b"parent\n  leaf\n");
    assert_eq!(
        run(&["-p2", "-o", "comm=", "--width=3", "-ww"]),
        b"parent\n"
    );
    fs::write(
        proc.process(2).join("status"),
        "Uid: 2 2 2 2\nGid: 1 1 1 1\nSigCgt: 0000000000000006\n",
    )
    .unwrap();
    let signals = run(&["s", "-p2", "--width=80", "--no-headers"]);
    assert!(
        signals.ends_with(b"00000006 S    ?          0:02 progr\n"),
        "{signals:?}"
    );
    for (layout, width) in [("X", "80"), ("-lF", "80"), ("-F", "60")] {
        let output = run(&[layout, "-p2", "--width", width]);
        assert!(
            output.ends_with(b"00:00:02 program ..\xff\n")
                || output.ends_with(b"0:02 program ..\xff\n"),
            "{layout}"
        );
    }
    fs::write(
        proc.process(4).join("stat"),
        "4 (peer) S 2 1 1 0 -1 0 0 0 0 0 90 0 0 0 30 10 1 0 100 10240 2",
    )
    .unwrap();
    for (layout, expected) in [
        ("-l", "90"),
        ("-ly", "90"),
        ("-lf", "90"),
        ("l", "30"),
        ("-lc", "9"),
    ] {
        let listing = run(&[layout, "-p4", "--delimiter=|"]);
        let mut lines = listing.split(|&b| b == b'\n');
        let pri = lines
            .next()
            .unwrap()
            .split(|&b| b == b'|')
            .position(|h| h == b"PRI")
            .unwrap();
        assert_eq!(
            lines.next().unwrap().split(|&b| b == b'|').nth(pri),
            Some(expected.as_bytes()),
            "{layout}"
        );
    }
    for flags in ["aux", "ax", "axu", "au"] {
        assert_eq!(run(&[&format!("-{flags}")]), run(&[flags]));
    }
    assert_eq!(run(&["3"]), run(&["p", "3"]));
    assert_eq!(
        run(&["-e", "--forest", "-o", "comm="]),
        b"init\nparent\n \\_ leaf\n \\_ peer\n"
    );
    fs::write(
        proc.process(4).join("cmdline"),
        b"abcdefghijklmnopqrstuvwxyz012345\0",
    )
    .unwrap();
    assert_eq!(
        run(&["-p4", "-o", "cmd=,comm="]),
        b"abcdefghijklmnopqrstuvwxyz0 peer\n"
    );
    assert_eq!(
        run(&["-p4", "-o", "comm:2=,args="]),
        b"pe abcdefghijklmnopqrstuvwxyz012345\n"
    );
    fs::write(
        proc.process(4).join("stat"),
        "4 (persistent-inst) S 2 1 1 0",
    )
    .unwrap();
    assert_eq!(
        run(&["-C", "persistent-install", "-o", "comm="]),
        b"persistent-inst\n"
    );
    for (width, expected) in [(None, None), (Some(80), Some(132)), (Some(160), Some(160))] {
        assert_eq!(
            Options::parse(vec![b"auxw"], width).unwrap().width,
            expected
        );
    }
    fs::write(
        proc.process(2).join("status"),
        b"Name:\tevil\nx\nPid:\t2\nUid:\t2 2\nGid:\t1 1\n",
    )
    .unwrap();
    fs::write(proc.process(4).join("status"), "Process 4 not found\n").unwrap();
    assert_eq!(run(&["-eo", "comm="]), b"init\nparent\nleaf\n");
    assert_eq!(
        run(&["-Lp3", "-o", "pid=,lwp=,times=,comm="]),
        b"      3       3       1 leaf\n      3       9       2 worker\n"
    );
    assert_eq!(run(&["-Lp2", "-o", "comm="]), b"parent\n");
    assert_eq!(run(&["-L", "-C", "worker", "-o", "comm="]), b"worker\n");
    assert_eq!(run(&["-L", "-C", "leaf", "-o", "comm="]), b"leaf\n");
    let zombie = proc.process(1);
    fs::create_dir(zombie.join("task")).unwrap();
    fs::write(zombie.join("stat"), "1 (job) Z 0 1 1 0").unwrap();
    fs::write(zombie.join("cmdline"), b"").unwrap();
    assert_eq!(
        run(&["-Lp1", "-o", "pid=,lwp=,state=,args="]),
        b"      1       1 Z [job] <defunct>\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wave_four() {
    let root = std::env::temp_dir().join(format!("ps-wave-{}", std::process::id()));
    let proc = Proc::new(&root);
    let dir = proc.process(5);
    fs::create_dir_all(dir.join("fd")).unwrap();
    fs::write(proc.procfs().join("uptime"), "50 0").unwrap();
    fs::write(proc.procfs().join("meminfo"), "MemTotal: 100 kB\n").unwrap();
    for pid in [5, 6] {
        let d = proc.process(pid);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("stat"),
            format!(
                "{pid} (job) R 1 5 5 0 -1 0 7 2 3 4 100 0 200 0 20 0 2 0 100 12288 2 0 4096 8192"
            ),
        )
        .unwrap();
        fs::write(
            d.join("status"),
            "Uid: 1 2 3 4\nGid: 5 6 7 8\nGroups: 6 9\nSigBlk: 0000000000000002\n",
        )
        .unwrap();
    }
    for tid in [8, 9] {
        let d = dir.join(format!("task/{tid}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("stat"),
            format!("{tid} (worker) R 1 5 5 0 -1 0 1 2 3 4 100 0 0 0 20 0 2 0 100 12288 2"),
        )
        .unwrap();
    }
    fs::write(dir.join("cmdline"), b"tool\0arg\0").unwrap();
    fs::write(dir.join("environ"), b"K=\xff\0X=Y\0").unwrap();
    fs::write(dir.join("io"), "read_bytes: 500\nsyscw: 4\n").unwrap();
    std::os::unix::fs::symlink("/gone", dir.join("fd/7")).unwrap();
    fs::write(dir.join("smaps"),"1000-2000 r-xp 0 00:00 1 /prog\nRss: 4 kB\nPss: 2 kB\nPrivate_Clean: 0 kB\nPrivate_Dirty: 0 kB\n2000-4000 rw-p 0 00:00 0 [heap]\nRss: 4 kB\nPss: 4 kB\nPrivate_Clean: 0 kB\nPrivate_Dirty: 4 kB\n").unwrap();
    std::os::unix::fs::symlink("/a\x1b\nb", proc.process(6).join("exe")).unwrap();
    fs::write(proc.process(6).join("environ"), b"K=\xff\x1b\n\0").unwrap();
    let cases: &[(&[&str], &[u8])] = &[
        (
            &["-m", "-Cjob", "--delimiter=|", "-opid=,tid="],
            b"5|-\n-|8\n-|9\n6|-\n",
        ),
        (
            &[
                "-p5",
                "--delimiter=|",
                "-ofsuid=,fsgid=,svuser=,sig_block=,flags=",
            ],
            b"4|8|3|0000000000000002|-\n",
        ),
        (
            &["-F", "-p", "99999999"],
            include_bytes!("../suite/golden/extra.out"),
        ),
        (
            &["-l", "-p", "99999999"],
            include_bytes!("../suite/golden/long.out"),
        ),
        (
            &["l", "-p", "99999999"],
            include_bytes!("../suite/golden/bsdlong.out"),
        ),
        (
            &["s", "-p", "99999999"],
            include_bytes!("../suite/golden/signals.out"),
        ),
        (
            &["v", "-p", "99999999"],
            include_bytes!("../suite/golden/virtual.out"),
        ),
        (
            &["X", "-p", "99999999"],
            include_bytes!("../suite/golden/registers.out"),
        ),
        (
            &["-lcy", "-p", "99999999"],
            include_bytes!("../suite/golden/scheduler.out"),
        ),
        (
            &["-O", "pri", "-p", "99999999"],
            include_bytes!("../suite/golden/preload.out"),
        ),
        (
            &["-T", "-p", "99999999"],
            include_bytes!("../suite/golden/spid.out"),
        ),
        (
            &["-fT", "-p", "99999999"],
            include_bytes!("../suite/golden/combined.out"),
        ),
        (
            &["-P", "-p", "99999999"],
            include_bytes!("../suite/golden/processor.out"),
        ),
        (
            &[
                "-o",
                "class,cls,pri,rtprio,sched,psr,maj_flt,min_flt,cp,cuc,cuu",
                "-p",
                "99999999",
            ],
            include_bytes!("../suite/golden/data.out"),
        ),
        (
            &["-D", "%Y", "-o", "lstart", "-p", "99999999"],
            include_bytes!("../suite/golden/date.out"),
        ),
        (
            &[
                "-o",
                "rbytes,rchars,rops,wbytes,wcbytes,wchars,wops",
                "-p",
                "99999999",
            ],
            include_bytes!("../suite/golden/io.out"),
        ),
        (
            &["-p6", "--delimiter=|", "-oexe=,environ="],
            b"/a..b|K=\xff..\n",
        ),
        (&["-q6,5", "-opid="], b"      6\n      5\n"),
        (&["H", "-p5", "-otid="], b"      8\n      9\n"),
        (
            &["m", "-p5", "--delimiter=|", "-opid=,tid=,comm="],
            b"5|-|job\n-|8|-\n-|9|-\n",
        ),
        (
            &["-m", "-p5", "--delimiter=|", "-opid=,tid=,times="],
            b"5|-|1\n-|8|1\n-|9|1\n",
        ),
        (&["e", "-p5", "-oargs="], b"tool arg K=\xff X=Y\n"),
        (
            &[
                "-p5",
                "--delimiter=|",
                "-ofds=,rbytes=,wops=,size=,trs=,drs=,pss=,uss=,environ=",
            ],
            b"1|500|4|8|4|8|6|4|K=\xff X=Y\n",
        ),
        (
            &["-p5", "--delimiter=|", "-osuid=,fgid=,supgid=,oom=,stackp="],
            b"3|8|6,9|-|-\n",
        ),
        (
            &["S", "-p5", "--delimiter=|", "-omin_flt=,maj_flt=,times="],
            b"9|7|3\n",
        ),
        (&["-p5", "--signames", "-oblocked="], b"INT\n"),
        (
            &["-p5", "--date-format=literal", "--delimiter=|", "-olstart="],
            b"literal\n",
        ),
    ];
    let mut failed = Vec::new();
    for (args, expected) in cases {
        let mut output = vec![];
        let result = execute(
            &proc,
            5,
            args.iter().map(|a| a.as_bytes()).collect(),
            None,
            &mut output,
        );
        if result.ok() != Some(!args.contains(&"99999999")) || output != *expected {
            eprintln!("{args:?} {:?}", std::str::from_utf8(&output));
            failed.push(args);
        }
    }
    // No smaps. Subtract in bytes before rounding each size to KiB.
    for (bounds, expected) in [("4096 7681", "3|8\n"), ("0 0", "0|12\n")] {
        fs::write(
            proc.process(6).join("stat"),
            format!("6 (job) R 1 5 5 0 -1 0 7 2 3 4 100 0 200 0 20 0 2 0 100 12288 2 0 {bounds}"),
        )
        .unwrap();
        let mut output = Vec::new();
        assert!(execute(
            &proc,
            5,
            vec![b"-p6", b"--delimiter=|", b"-otrs=,drs="],
            None,
            &mut output
        )
        .unwrap());
        assert_eq!(output, expected.as_bytes());
    }
    fs::remove_dir_all(root).unwrap();
    assert!(failed.is_empty(), "{failed:?}");
}
