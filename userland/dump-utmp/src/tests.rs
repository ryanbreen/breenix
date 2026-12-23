//! What the suite cannot hold: the answers that differ from the reference's.
use super::*;

fn record(user: &str, seconds: i64) -> Vec<u8> {
    let record = Record { kind: 7, pid: 9, seconds, user: user.into(), line: "tty1".into(), id: *b"1\0\xff~", ..Default::default() };
    record.encode(Layout::Wide).unwrap()
}

fn go(name: &str, data: &[u8], options: &str) -> (u8, Vec<u8>, String) {
    let path = std::env::temp_dir().join(format!("dump-utmp-{name}-{}", std::process::id()));
    fs::write(&path, data).unwrap();
    let mut args: Vec<OsString> = options.split_whitespace().map(Into::into).collect();
    args.push(path.clone().into());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &Zone::utc(), &mut out, &mut err);
    fs::remove_file(path).unwrap();
    (status, out, String::from_utf8(err).unwrap())
}

#[test]
fn a_partial_record_at_the_end_is_left_out() {
    // The reference ends on a signal for -r here.
    let whole = [record("bob", 1), record("zed", 2)].concat();
    let cut = [whole.as_slice(), &record("root", 3)[..100]].concat();
    let (status, out, err) = go("partial", &cut, "-r");
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(out, go("whole", &whole, "-r").1);
    let users: Vec<&[u8]> = out.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| &l[..3]).collect();
    assert_eq!(users, [b"zed", b"bob"]);
    // Raw records are copied as they are.
    assert_eq!(go("raw", &cut, "-R").1, whole);
}

#[test]
fn an_id_shows_all_four_bytes() {
    let line = go("id", &record("bob", 0), "").1;
    assert!(String::from_utf8(line).unwrap().contains("|7|1 ?~|    9|"));
}

#[test]
fn help_and_version_are_successes() {
    let (status, out, _) = go("help", b"", "-h");
    assert!(status == 0 && out.starts_with(b"Usage: dump-utmp"));
    let version = concat!("dump-utmp (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(go("version", b"", "--version").1, version.as_bytes());
}

#[test]
fn an_unknown_option_is_named_and_passed_over() {
    let data = [record("bob", 1), record("zed", 2)].concat();
    let (status, out, err) = go("unknown", &data, "-xn1 --bogus");
    assert_eq!((status, out.iter().filter(|&&b| b == b'\n').count()), (0, 1));
    assert_eq!(err, "dump-utmp: invalid option -- 'x'\ndump-utmp: unrecognized option '--bogus'\n");
}
