use super::*;
use std::os::unix::ffi::OsStrExt;

fn os(bytes: &[u8]) -> &OsStr {
    OsStr::from_bytes(bytes)
}

#[test]
fn a_failed_stop_names_the_most_specific_match() {
    // The name wins over the executable, the executable over the pid file,
    // and the pid file over the user, which is shown as given.
    let pid = Some(os(b"run.pid"));
    type Row<'a> = (
        Option<&'a OsStr>,
        Option<&'a OsStr>,
        Option<&'a OsStr>,
        Option<&'a OsStr>,
        &'a [u8],
    );
    let cases: [Row; 5] = [
        (
            Some(os(b"sh")),
            Some(os(b"/bin/sh")),
            pid,
            Some(os(b"0")),
            b"sh",
        ),
        (None, Some(os(b"/bin/sh")), pid, None, b"/bin/sh"),
        (
            None,
            None,
            pid,
            Some(os(b"0")),
            b"process in pidfile 'run.pid'",
        ),
        (
            None,
            None,
            None,
            Some(os(b"65534")),
            b"process(es) owned by '65534'",
        ),
        (Some(os(b"a\xffb")), None, None, None, b"a\xffb"),
    ];
    for (name, exec, file, user, what) in cases {
        let mut expected = b"No ".to_vec();
        expected.extend_from_slice(what);
        expected.extend_from_slice(b" found running; none killed.\n");
        assert_eq!(nothing_to_stop(name, exec, file, user), expected);
    }
}

#[test]
fn a_stop_without_a_match_is_a_usage_error() {
    let args = [OsString::from("-K")];
    let parsed = bu_opt::getopt_native(OPTIONS, &args).unwrap();
    let err = run(parsed).unwrap_err();
    let usage = err
        .get_ref()
        .and_then(|e| e.downcast_ref::<Usage>())
        .unwrap();
    assert_eq!(
        usage.0,
        "need at least one of --exec, --pid, --ppid, --pidfile, --user or --name"
    );
}
