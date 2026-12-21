use super::*;

fn check(proc: &Proc, name: &str, args: &[&OsStr]) -> io::Result<bool> {
    let words: Vec<_> = args.iter().map(OsString::from).collect();
    let (parsed, sig) = parse_args(name, &words).map_err(|_| syntax("parse"))?;
    select::run(proc, name, parsed, sig)
}

#[test]
fn environment_matches_whole_entries_and_preserves_bytes() {
    let (proc, _) = fixture("env", "worker");
    let path = proc.process(42).join("environ");
    fs::write(&path, b"X=one\0XY=two\0RAW=\xff=3\0").unwrap();
    let matches = |value: &[u8]| {
        check(
            &proc,
            "pgrep",
            &[
                "--quiet".as_ref(),
                "--env".as_ref(),
                OsStr::from_bytes(value),
            ],
        )
        .unwrap()
    };
    assert!(matches(b"Y,RAW=\xff=3"));
    assert!(matches(b"X"));
    assert!(!matches(b"X=on"));
    assert!(!matches(b"RA"));
    fs::remove_file(path).unwrap();
    assert!(!matches(b"X"));
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

// cgroups(7): a cgroup v2 membership is the "0::PATH" line of
// /proc/PID/cgroup. A process without that file (Breenix, or one that has
// gone) matches no name, as the pinned reference's --cgroup=test does.
#[test]
fn cgroup_matches_the_v2_path_only() {
    let (proc, _) = fixture("cgroup", "worker");
    let matches = |names: &str| {
        check(&proc, "pgrep", &["--quiet".as_ref(), "--cgroup".as_ref(), names.as_ref()])
            .unwrap()
    };
    assert!(!matches("/"));
    let path = proc.process(42).join("cgroup");
    fs::write(&path, "1:cpu:/legacy\n0::/jobs/a\n").unwrap();
    assert!(matches("/x,/jobs/a"));
    assert!(!matches("/jobs"));
    assert!(!matches("/legacy"));
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

#[test]
fn thread_selection_uses_own_stat_and_group_cmdline() {
    let (proc, _) = fixture("threads", "worker");
    let task = proc.process(42).join("task/88");
    fs::create_dir_all(&task).unwrap();
    fs::write(task.join("stat"), "88 (helper) R 7 0 0 0").unwrap();
    fs::write(proc.process(42).join("cmdline"), b"work\0now\0").unwrap();
    for args in [["-wx", "helper"], ["-wfx", "work now"]] {
        assert!(check(
            &proc,
            "pgrep",
            &["--quiet".as_ref(), args[0].as_ref(), args[1].as_ref()]
        )
        .unwrap());
    }
    assert!(!check(&proc, "pidwait", &["-wx".as_ref(), "absent".as_ref()]).unwrap());
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

#[test]
fn locked_pidfile_is_required() {
    let (proc, _) = fixture("locked", "worker");
    let file = proc.procfs().parent().unwrap().join("worker.pid");
    fs::write(&file, b"42\n").unwrap();
    let run = || {
        check(
            &proc,
            "pgrep",
            &["--quiet".as_ref(), "-LF".as_ref(), file.as_os_str()],
        )
    };
    assert_eq!(run().unwrap_err().to_string(), "pidfile not locked");
    let holder = fs::File::open(&file).unwrap();
    holder.try_lock_shared().unwrap();
    assert_eq!(run().unwrap_err().to_string(), "pidfile not locked");
    holder.unlock().unwrap();
    holder.try_lock().unwrap();
    assert!(run().unwrap());
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

#[test]
fn queue_takes_a_signed_int_before_selection() {
    let (proc, _) = fixture("queue", "worker");
    let run = |value: &str| {
        check(
            &proc,
            "pkill",
            &["-q".as_ref(), value.as_ref(), "absent".as_ref()],
        )
    };
    assert!(!run("-42").unwrap());
    assert!(run("2147483648").is_err());
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}
