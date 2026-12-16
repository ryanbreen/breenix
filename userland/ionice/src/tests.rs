use super::*;

#[test]
fn exec_status_distinguishes_missing_from_non_executable() {
    use io::ErrorKind::{NotFound, PermissionDenied};
    let statuses =
        [NotFound, PermissionDenied].map(|kind| exec_error(OsStr::new("cmd"), kind.into()).1);
    assert_eq!(statuses, [127, 126]);
}

#[test]
fn selector_and_priority() {
    // tools/bcapture/ioprio.txt: selector values and best-effort encodings.
    for (flag, selector) in [("-p", 1), ("-P", 2), ("-u", 3)] {
        let args = [flag, "19", "--class", "best-effort", "-n6", "20"].map(OsString::from);
        let mut calls = vec![];
        let cmd = run(
            &args,
            |which, id, value| {
                calls.push((which, id, value));
                Ok(0)
            },
            &mut Vec::new(),
        )
        .unwrap();
        assert!(cmd.is_empty());
        assert_eq!(
            calls,
            [(selector, 19, Some(16390)), (selector, 20, Some(16390))]
        );
    }
}

#[test]
fn exec_uses_self_and_keeps_argument_bytes_after_denial() {
    let args = ["-t", "-c1", "cmd", "-n"].map(OsString::from);
    let mut words = args.to_vec();
    words.push(OsStr::from_bytes(b"\xff").to_owned());
    let mut request = None;
    let cmd = run(
        &words,
        |which, id, value| {
            request = Some((which, id, value));
            Err(io::ErrorKind::PermissionDenied.into())
        },
        &mut Vec::new(),
    )
    .unwrap();
    // ionice(1) default 4, realtime class 1. Shift from tools/bcapture/ioprio.txt.
    assert_eq!(request, Some((1, 0, Some((1 << 13) + 4))));
    assert_eq!(cmd, &words[2..]);
}
