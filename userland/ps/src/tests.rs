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
    assert_eq!(run(&["-p3", "-oargs="]), b"program ..?\n");
    assert!(run(&["aux"]).starts_with(b"USER         PID %CPU %MEM"));
    assert!(run(&["-ef"]).ends_with(b"program ..?\n"));
    assert_eq!(
        run(&["axk-pid", "--headers", "--rows=3", "-o", "comm"]),
        b"COMMAND\npeer\nleaf\nCOMMAND\nparent\ninit\n"
    );
    assert_eq!(run(&["-p2,3", "-H", "-o", "comm="]), b"parent\n  leaf\n");
    assert_eq!(
        run(&["-p2", "-o", "comm=", "--width=3", "-ww"]),
        b"parent\n"
    );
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
