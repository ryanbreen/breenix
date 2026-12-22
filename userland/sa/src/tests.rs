use super::*;
use std::path::PathBuf;

/// A version 3 record with the fields sa sums.
fn record(comm: &[u8], flag: u8, uid: u32, times: [u16; 4], etime: f32, mem: u16, io: u16) -> [u8; bu_acct::RECORD] {
    let mut r = [0u8; bu_acct::RECORD];
    r[0] = flag;
    r[1] = 3;
    r[8..12].copy_from_slice(&uid.to_ne_bytes());
    r[28..32].copy_from_slice(&etime.to_ne_bytes());
    r[32..34].copy_from_slice(&times[0].to_ne_bytes());
    r[34..36].copy_from_slice(&times[1].to_ne_bytes());
    r[36..38].copy_from_slice(&mem.to_ne_bytes());
    r[38..40].copy_from_slice(&io.to_ne_bytes());
    r[42..44].copy_from_slice(&times[2].to_ne_bytes());
    r[44..46].copy_from_slice(&times[3].to_ne_bytes());
    r[48..48 + comm.len()].copy_from_slice(comm);
    r
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sa-test-{}-{name}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn call(args: &[&OsStr], input: &[u8]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(|a| a.to_os_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut &input[..], &mut out, &mut err);
    (status, String::from_utf8_lossy(&out).into_owned(), String::from_utf8(err).unwrap())
}


#[test]
fn merging_adds_records_to_the_summary_rows() {
    let dir = scratch("merge");
    let (sav, usr, acct) = (dir.join("sav"), dir.join("usr"), dir.join("acct"));
    // The suite's one.sav and one.pacct: two earlier calls of cc, then two more.
    fs::write(&sav, cc_row()).unwrap();
    let mut data = record(b"cc", 0, 0, [1300, 200, 900, 7], 4100.0, (1 << 13) | 5000, 1700).to_vec();
    data.extend_from_slice(&record(b"cc", 0, 0, [1100, 170, 800, 5], 3300.0, (1 << 13) | 4750, 1900));
    fs::write(&acct, &data).unwrap();
    let (status, out, err) = call(
        &["-s".as_ref(), "--other-savacct-file".as_ref(), sav.as_os_str(), "--other-usracct-file".as_ref(), usr.as_os_str(), acct.as_os_str()],
        b"",
    );
    assert_eq!((status, out.as_str(), err.as_str()), (0, "", ""));
    let merged = fs::read(&sav).unwrap();
    assert_eq!(merged.len(), SAV_ROW);
    assert_eq!(&merged[..2], b"cc");
    assert_eq!(merged[16], 0, "not forked");
    assert_eq!(u64::from_ne_bytes(merged[24..32].try_into().unwrap()), 4);
    // The doubles the reference wrote for the same merge, bit for bit.
    let bits: Vec<u64> = merged[32..].chunks(8).map(|c| u64::from_ne_bytes(c.try_into().unwrap())).collect();
    assert_eq!(
        bits,
        [44.5f64, 6.95, 144.0, 38500.0, 72.0, 3400.0, 24.0, 0.0].map(f64::to_bits),
        "user, system, real, memory, I/O, minor faults, and the rest"
    );
    let users = fs::read(&usr).unwrap();
    assert_eq!(users.len(), USR_ROW);
    assert_eq!(u64::from_ne_bytes(users[32..40].try_into().unwrap()), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn threshold_prompts_in_order_and_lumps_the_yes_answers() {
    let dir = scratch("junk");
    let acct = dir.join("acct");
    let mut data = Vec::new();
    for (comm, flag, ticks) in [(&b"cc"[..], 0, 500), (b"cc", 0, 400), (b"make", 0, 300), (b"grep", bu_acct::AFORK, 200)] {
        data.extend_from_slice(&record(comm, flag, 0, [ticks, 0, 0, 0], 100.0, 400, 0));
    }
    fs::write(&acct, &data).unwrap();
    let (status, out, _) = call(&["-i".as_ref(), "-v".as_ref(), "1".as_ref(), acct.as_os_str()], b"n\ny\n");
    assert_eq!(status, 0);
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap(),
        "Junk `            make'? Junk `            grep'?        4       0.07re       0.23cp         0avio       100k"
    );
    assert_eq!(lines.next().unwrap(), "       2       0.03re       0.15cp         0avio       100k   cc");
    assert_eq!(lines.next().unwrap(), "       1       0.02re       0.05cp         0avio       100k   ***other");
    assert_eq!(lines.next().unwrap(), "       1       0.02re       0.03cp         0avio       100k   **junk***");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_lumped_rows_print_nothing() {
    let dir = scratch("lumped");
    let acct = dir.join("acct");
    let mut data = record(b"cc", 0, 0, [5, 0, 0, 0], 10.0, 400, 0).to_vec();
    data.extend_from_slice(&record(b"ls", 0, 0, [3, 0, 0, 0], 10.0, 400, 0));
    fs::write(&acct, &data).unwrap();
    assert_eq!(call(&["-i".as_ref(), acct.as_os_str()], b""), (0, String::new(), String::new()));
    let (_, out, _) = call(&["-i".as_ref(), "-a".as_ref(), acct.as_os_str()], b"");
    assert_eq!(out.lines().count(), 3);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ksec_prints_per_call_memory_but_sorts_by_the_sum() {
    let s = Sums { count: 2, user: 0.1, sys: 0.03, mem: 650.0, ..Sums::default() };
    assert_eq!(format!("{:.0}", s.ksec()), "42");
    assert!((s.ksec_order() - 84.5).abs() < 1e-9);
    let idle = Sums { count: 2, mem: 325.0, ..Sums::default() };
    assert_eq!((idle.ksec(), idle.ksec_order()), (325.0, 325.0));
}

/// The reference writes these refusals to standard output, after its own
/// path (`/usr/sbin/sa:` in the pinned image), which no other install can
/// reproduce, so the suite has no golden for them.
#[test]
fn conflicting_reports_and_extra_files_are_refused_on_standard_output() {
    for (args, message) in [
        (&["-u", "-m", "acct.pacct"][..], "sa: can't specify `--merge' or `--user-summary' or `--group-summary' with `--print-users'\n"),
        (&["-s", "-m", "acct.pacct"][..], "sa: can't specify `--user-summary' or `--group-summary' with `--merge'\n"),
        (&["-s", "--group-summary"][..], "sa: can't specify `--user-summary' or `--group-summary' with `--merge'\n"),
        (&["-i", "small.pacct", "acct.pacct"][..], "sa: extra arguments `small.pacct', `acct.pacct' -- aborting\n"),
        (&["-i", "--ahz", "0", "small.pacct"][..], "sa: AHZ must be one or greater\n"),
        (&["-i", "-v", "x", "small.pacct"][..], "sa: threshold must be one or greater\n"),
    ] {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        assert_eq!(call(&args, b""), (1, message.to_string(), String::new()), "{args:?}");
    }
}

/// The suite's one.sav row for cc: two calls, not forked.
fn cc_row() -> Vec<u8> {
    let mut row = b"cc".to_vec();
    row.resize(16, 0);
    row.extend_from_slice(&0u64.to_ne_bytes());
    row.extend_from_slice(&2u64.to_ne_bytes());
    for d in [20.5f64, 3.25, 70.0, 19000.0, 36.0, 1700.0, 12.0, 0.0] {
        row.extend_from_slice(&d.to_ne_bytes());
    }
    row
}

fn merge_args<'a>(sav: &'a std::path::Path, usr: &'a std::path::Path, acct: &'a std::path::Path) -> Vec<&'a OsStr> {
    vec![
        "-s".as_ref(),
        "--other-savacct-file".as_ref(),
        sav.as_os_str(),
        "--other-usracct-file".as_ref(),
        usr.as_os_str(),
        acct.as_os_str(),
    ]
}

#[test]
fn a_merge_that_cannot_read_a_summary_fails_and_keeps_both() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("unreadable");
    let (sav, usr, acct) = (dir.join("sav"), dir.join("usr"), dir.join("acct"));
    fs::write(&acct, record(b"cc", 0, 0, [1300, 200, 900, 7], 4100.0, 400, 1700)).unwrap();

    // A summary that opens but does not read: a directory.
    fs::write(&sav, cc_row()).unwrap();
    fs::create_dir(&usr).unwrap();
    let (status, out, err) = call(&merge_args(&sav, &usr, &acct), b"");
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(err.starts_with("sa: cannot read "), "{err}");
    assert_eq!(fs::read(&sav).unwrap(), cc_row(), "the command totals are untouched");
    fs::remove_dir(&usr).unwrap();

    // A summary that does not open: write-only, as the review found.
    fs::set_permissions(&sav, fs::Permissions::from_mode(0o200)).unwrap();
    if File::open(&sav).is_err() {
        let (status, out, err) = call(&merge_args(&sav, &usr, &acct), b"");
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.starts_with("sa: cannot read "), "{err}");
        assert!(!usr.exists(), "nothing is written");
        fs::set_permissions(&sav, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&sav).unwrap(), cc_row(), "the command totals are untouched");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_merge_that_cannot_write_one_summary_changes_neither() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("unwritable");
    let locked = dir.join("locked");
    fs::create_dir(&locked).unwrap();
    let (sav, usr, acct) = (dir.join("sav"), locked.join("usr"), dir.join("acct"));
    fs::write(&sav, cc_row()).unwrap();
    fs::write(&usr, b"").unwrap();
    fs::write(&acct, record(b"cc", 0, 0, [1300, 200, 900, 7], 4100.0, 400, 1700)).unwrap();
    // The user summary's directory takes no new files, so its replacement
    // cannot be staged; a privileged run can, and skips the check.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    if File::create(locked.join("probe")).is_err() {
        let (status, out, err) = call(&merge_args(&sav, &usr, &acct), b"");
        assert_eq!((status, out.as_str()), (1, ""));
        assert!(err.starts_with("sa: cannot write "), "{err}");
        assert_eq!(fs::read(&sav).unwrap(), cc_row(), "the command totals are untouched");
        assert_eq!(fs::read(&usr).unwrap(), b"");
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

/// Both replacements are staged, but the user summary will not rename into
/// place (an immutable file, as the review found): the command summary goes
/// back to its old totals, or is missing again if it was missing, so a
/// retried merge never counts the same records twice.
#[test]
fn a_merge_whose_second_rename_fails_restores_the_first() {
    let dir = scratch("rename");
    let (sav, usr) = (dir.join("sav"), dir.join("usr"));
    for before in [Some(cc_row()), None] {
        match &before {
            Some(bytes) => fs::write(&sav, bytes).unwrap(),
            None => {
                let _ = fs::remove_file(&sav);
            }
        }
        fs::write(&usr, b"old users").unwrap();
        let files = [(sav.as_os_str(), b"new commands".to_vec()), (usr.as_os_str(), b"new users".to_vec())];
        let mut refuse_users = |from: &Path, to: &Path| {
            if to.file_name() == Some(OsStr::new("usr")) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        };
        let (path, e) = replace_by(&files, &mut refuse_users).unwrap_err();
        assert!(Path::new(&path).ends_with("usr"), "{path:?}");
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&sav).ok(), before, "the command totals are as they were");
        assert_eq!(fs::read(&usr).unwrap(), b"old users");
        let mut left: Vec<OsString> = fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        left.sort();
        let expected: &[&str] = if before.is_some() { &["sav", "usr"] } else { &["usr"] };
        assert_eq!(left, expected, "no staged or saved copies are left");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_first_byte_after_the_name_is_the_fork_flag() {
    let dir = scratch("padding");
    let (sav, usr, acct) = (dir.join("sav"), dir.join("usr"), dir.join("acct"));
    let mut row = cc_row();
    // The seven bytes after the flag are padding the reference leaves as
    // they were in memory.
    row[17] = 1;
    fs::write(&sav, &row).unwrap();
    fs::write(&acct, b"").unwrap();
    let args: Vec<&OsStr> =
        vec!["-a".as_ref(), "--other-savacct-file".as_ref(), sav.as_os_str(), "--other-usracct-file".as_ref(), usr.as_os_str(), acct.as_os_str()];
    let (status, out, _) = call(&args, b"");
    assert_eq!(status, 0);
    assert!(out.lines().nth(1).unwrap().ends_with("   cc"), "{out}");
    fs::remove_dir_all(dir).unwrap();
}
