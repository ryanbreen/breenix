use super::*;

#[test]
fn guest_is_not_counted_twice_and_reset_does_not_wrap() {
    let old = [20, 0, 55, 0, 0, 0, 0, 0, 5, 0];
    let now = [40, 0, 3, 80, 0, 0, 0, 0, 10, 0];
    assert_eq!(cpu(now, old), [15., 0., 0., 0., 0., 0., 0., 5., 0., 80.]);
}
#[test]
fn sector_deltas_and_await() {
    let old = disks(b"8 0 vd\xff 10 0 40 20 10 0 10 20 0 0 0\n").unwrap();
    let now = disks(b"8 0 vd\xff 14 0 60 32 12 0 20 22 0 30 40\n").unwrap();
    let d = delta(now[b"vd\xff".as_slice()], old[b"vd\xff".as_slice()]);
    assert_eq!(rates(&d, 2., 2.), [3., 5., 2.5, 0.]);
    assert_eq!(await_ms(&d, 0), 3.);
}
#[test]
fn history_replays_bytes_and_rejects_torn_tail() {
    let mut bytes = vec![];
    let mut sample = history::Record::new(100);
    sample
        .fields
        .insert(b"stat".to_vec(), b"cpu 1 0 0 3\n".to_vec());
    sample
        .fields
        .insert(b"comment".to_vec(), b"\xff\n".to_vec());
    sample.write(&mut bytes).unwrap();
    let decoded = history::Record::read(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(decoded.fields, sample.fields);
    bytes.pop();
    assert!(history::Record::read(&mut &bytes[..]).is_err());
}
#[test]
fn replay_reports_the_recording_system() {
    let mut sample = history::Record::new(100);
    assert!(sample.system().is_none());
    sample
        .fields
        .insert(b"system".to_vec(), b"Linux\0h\xff\x006.1\0aarch64".to_vec());
    let mut bytes = vec![];
    sample.write(&mut bytes).unwrap();
    let decoded = history::Record::read(&mut &bytes[..]).unwrap().unwrap();
    assert_eq!(
        decoded.system().unwrap(),
        [&b"Linux"[..], b"h\xff", b"6.1", b"aarch64"].map(<[u8]>::to_vec)
    );
    let mut out = vec![];
    header(&mut out, 0, 2, &decoded.system().unwrap()).unwrap();
    assert!(out.starts_with(b"Linux 6.1 (h\xff) \t"));
    sample
        .fields
        .insert(b"system".to_vec(), b"Linux\0h\x006.1".to_vec());
    assert!(sample.system().is_none());
}
/// A private directory for one test's files.
fn scratch(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("bu-activity-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir
}
/// The report `name` prints for an activity file holding `records`.
fn replay(name: &str, args: &[&str], records: &[history::Record]) -> Result<String> {
    let dir = scratch(&format!("{name}-{}", args.join("")));
    let path = dir.join("sa01");
    let mut bytes = b"BUSA\x01\0\0\0".to_vec();
    bytes.extend_from_slice(b"19700101\0");
    for r in records {
        r.write(&mut bytes)?;
    }
    fs::write(&path, bytes)?;
    let mut argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    if name == "sadf" {
        argv.insert(1, path.clone().into());
    } else {
        argv.extend([OsString::from("-f"), path.clone().into()]);
    }
    let mut out = vec![];
    let result = report::run(name, &Args::parse(name, argv)?, &mut out);
    fs::remove_dir_all(dir)?;
    result.map(|_| String::from_utf8_lossy(&out).into_owned())
}
fn system(r: &mut history::Record) {
    r.fields
        .insert(b"system".to_vec(), b"Linux\0h\x006.1\0aarch64".to_vec());
}
/// A sample of a 1-CPU system that has run `ticks` ticks.
fn one_cpu(time: u64, ticks: u64) -> history::Record {
    let mut r = history::Record::new(time);
    system(&mut r);
    let stat = format!("cpu 0 0 0 {ticks}\ncpu0 0 0 0 {ticks}\n");
    r.fields.insert(b"stat".to_vec(), stat.into_bytes());
    r.fields
        .insert(b"uptime".to_vec(), format!("{time} 0\n").into_bytes());
    r
}
/// A restart written by sadc: the recording system and its CPU count.
fn restart(time: u64, cpus: &[u8]) -> history::Record {
    let mut r = history::Record::new(time);
    system(&mut r);
    r.fields.insert(b"cpus".to_vec(), cpus.to_vec());
    r
}
#[test]
fn restart_reports_its_own_cpu_count() {
    // The reference prints a restart's own CPU count, whether or not a
    // sample follows it, and for a file that holds only the restart.
    let last = [one_cpu(10, 100), one_cpu(20, 200), restart(35, b"4")];
    let text = replay("sar", &["-u"], &last).unwrap();
    assert!(text.contains("LINUX RESTART\t(4 CPU)\n"), "{text}");
    let only = replay("sar", &["-u"], &[restart(35, b"4")]).unwrap();
    assert!(only.starts_with("Linux 6.1 (h) \t"), "{only}");
    assert!(only.contains("_aarch64_\t(4 CPU)\n\n"), "{only}");
    assert!(only.ends_with("     LINUX RESTART\t(4 CPU)\n"), "{only}");
    assert_eq!(
        replay("sadf", &["-p", "--", "-u"], &[restart(35, b"4")]).unwrap(),
        "h\t-1\t1970-01-01 00:00:35 UTC\tLINUX-RESTART\t(4 CPU)\n"
    );
    // Restarts written before they carried a count name no count, rather
    // than one with no counters behind it.
    let legacy = [one_cpu(10, 100), history::Record::new(35)];
    let text = replay("sar", &["-u"], &legacy).unwrap();
    assert!(text.ends_with("     LINUX RESTART\n"), "{text}");
    let text = replay("sar", &["-u"], &[history::Record::new(35)]).unwrap();
    assert!(!text.contains("CPU)"), "{text}");
    assert!(text.ends_with("     LINUX RESTART\n"), "{text}");
}
#[test]
fn summary_reports_errors_other_than_a_missing_file() {
    let dir = scratch("sa2");
    fs::write(dir.join("plain"), b"").unwrap();
    let missing = dir.join("absent/sa01");
    let unreadable = dir.join("plain/sa01");
    let run = |path: &Path| {
        let argv = vec![OsString::from("-f"), path.into()];
        report::run("sa2", &Args::parse("sa2", argv).unwrap(), &mut vec![])
    };
    assert!(run(&missing).is_ok());
    assert!(run(&unreadable).is_err());
    fs::remove_dir_all(dir).unwrap();
}
