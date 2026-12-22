use super::*;

fn record(comm: &[u8], flag: u8, tty: u16, uid: u32, btime: u32) -> [u8; bu_acct::RECORD] {
    let mut r = [0u8; bu_acct::RECORD];
    r[0] = flag;
    r[1] = 3;
    r[2..4].copy_from_slice(&tty.to_ne_bytes());
    r[4..8].copy_from_slice(&256u32.to_ne_bytes());
    r[8..12].copy_from_slice(&uid.to_ne_bytes());
    r[16..20].copy_from_slice(&100u32.to_ne_bytes());
    r[20..24].copy_from_slice(&1u32.to_ne_bytes());
    r[24..28].copy_from_slice(&btime.to_ne_bytes());
    r[28..32].copy_from_slice(&150.0f32.to_ne_bytes());
    r[32..34].copy_from_slice(&7u16.to_ne_bytes());
    r[36..38].copy_from_slice(&((2u16 << 13) | 1093).to_ne_bytes());
    r[48..48 + comm.len()].copy_from_slice(comm);
    r
}

#[test]
fn a_line_has_every_field_in_its_column() {
    let r = Record::parse(&record(b"make", bu_acct::AFORK, 136 << 8 | 1, 4000000, 1700000060));
    let text = line(&r, &mut Terminals::without_dev(), &Clock::utc());
    assert_eq!(
        String::from_utf8(text).unwrap(),
        "make            |v3|     7.00|     0.00|   150.00|4000000|     0| 69952.00|     0.00|     100|       1| F   |       1|pts/1   |Tue Nov 14 22:14:20 2023\n"
    );
}

#[test]
fn control_characters_in_names_print_as_they_are() {
    let r = Record::parse(&record(b"a\x01b\n", 0, 0, 0, 1700000000));
    let text = line(&r, &mut Terminals::without_dev(), &Clock::utc());
    assert!(text.starts_with(b"a\x01b\n            |v3|"));
    assert!(text.ends_with(b"|__      |Tue Nov 14 22:13:20 2023\n"));
}

fn call(args: &[&str]) -> (u8, Vec<u8>, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut out, &mut err);
    (status, out, String::from_utf8(err).unwrap())
}

#[test]
fn argument_errors() {
    let (status, _, err) = call(&[]);
    assert_eq!(status, 1);
    assert!(err.starts_with("dump-acct: no accounting file named\n"));
    for bad in ["abc", "0", "-2"] {
        let (status, out, err) = call(&["-n", bad, "f"]);
        assert_eq!((status, out.len()), (1, 0), "{bad}");
        assert_eq!(err, "dump-acct: number of lines to print must be positive and non-zero\n");
    }
    let (status, _, err) = call(&["-R", "--format", "2", "f"]);
    assert_eq!(status, 1);
    assert!(err.contains("only version 3"));
}

#[test]
fn unknown_long_options_warn_and_the_run_goes_on() {
    let (status, _, err) = call(&["--bogus", "-n", "--x", "missing-file"]);
    // "--x" is -n's value here, so the count is invalid; --bogus only warns.
    assert_eq!(status, 1);
    assert_eq!(
        err,
        "dump-acct: unrecognized option '--bogus'\ndump-acct: number of lines to print must be positive and non-zero\n"
    );
    let (status, _, err) = call(&["--bogus", "missing-file"]);
    assert_eq!(status, 0);
    assert!(err.ends_with("couldn't open file 'missing-file': No such file or directory\n"), "{err}");
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dump-acct-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn num_stops_at_the_last_record_before_opening_another_file() {
    let dir = scratch("num");
    let two = dir.join("two");
    let mut data = record(b"cc", 0, 0, 0, 1700000000).to_vec();
    data.extend_from_slice(&record(b"ls", 0, 0, 0, 1700000000));
    std::fs::write(&two, data).unwrap();
    let missing = dir.join("missing");
    let (status, out, err) = call(&["-n", "2", two.to_str().unwrap(), missing.to_str().unwrap()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out.split(|&b| b == b'\n').filter(|l| !l.is_empty()).count(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A FIFO whose writer sends two records and then holds it open: reading
/// forward with -n 2 must finish without waiting for the end of the file.
#[test]
fn reading_forward_takes_records_as_they_come() {
    use std::{io::Write as _, sync::mpsc, thread, time::Duration};
    let dir = scratch("fifo");
    let fifo = dir.join("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());
    let (release, held) = mpsc::channel::<()>();
    let writer = {
        let fifo = fifo.clone();
        thread::spawn(move || {
            let mut pipe = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
            pipe.write_all(&record(b"cc", 0, 0, 0, 1700000000)).unwrap();
            pipe.write_all(&record(b"ls", 0, 0, 0, 1700000000)).unwrap();
            let _ = held.recv_timeout(Duration::from_secs(30));
        })
    };
    let (done, finished) = mpsc::channel();
    let path = fifo.to_str().unwrap().to_owned();
    thread::spawn(move || {
        let _ = done.send(call(&["-n", "2", &path]));
    });
    let result = finished.recv_timeout(Duration::from_secs(10));
    release.send(()).unwrap();
    writer.join().unwrap();
    let (status, out, err) = result.expect("dump-acct waited for the end of the FIFO");
    assert_eq!((status, err.as_str()), (0, ""));
    assert!(out.starts_with(b"cc   "));
    std::fs::remove_dir_all(dir).unwrap();
}

/// An input shared with the next reader, as `dump-acct -n 1 - <&4; cat <&4`
/// shares standard input: -n 1 takes the first record and leaves the second
/// for whoever reads next.
#[test]
fn num_leaves_the_records_past_the_last_for_the_next_reader() {
    let dir = scratch("shared");
    let path = dir.join("two");
    let mut data = record(b"cc", 0, 0, 0, 1700000000).to_vec();
    data.extend_from_slice(&record(b"ls", 0, 0, 0, 1700000000));
    std::fs::write(&path, &data).unwrap();
    let shared = File::open(&path).unwrap();
    let next_reader = shared.try_clone().unwrap();
    let settings = Settings { limit: Some(1), ..Settings::default() };
    let mut left = settings.limit;
    let mut out = Vec::new();
    let status = dump(shared, &settings, &mut left, &mut Terminals::without_dev(), &Clock::utc(), &mut out);
    assert_eq!(status, Some(0));
    assert!(out.starts_with(b"cc   "));
    let mut rest = Vec::new();
    (&next_reader).read_to_end(&mut rest).unwrap();
    assert_eq!(rest.len(), bu_acct::RECORD, "the next reader gets the second record");
    assert_eq!(rest, data[bu_acct::RECORD..]);
    std::fs::remove_dir_all(dir).unwrap();
}
