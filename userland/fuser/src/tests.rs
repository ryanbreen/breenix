use super::run;
#[path = "../../crates/bu-holds/fixture.rs"]
mod fixture;
use fixture::Fixture;
use std::os::unix::ffi::OsStrExt;
fn check(p: &bu_proc::Proc, args: &[&[u8]]) -> (u8, Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (vec![], vec![]);
    let status = run(p, args, &mut out, &mut err, |_, _| {
        panic!("unexpected signal")
    })
    .unwrap();
    (status, out, err)
}
#[test]
fn hard_link_and_signal() {
    let f = Fixture::new("signal");
    let alias = f.1.join("alias");
    std::fs::hard_link(f.1.join("tree/sub/file"), &alias).unwrap();
    let mut sent = vec![];
    let mut out = vec![];
    let mut err = vec![];
    let status = run(
        &f.0,
        &[b"-vk", alias.as_os_str().as_bytes()],
        &mut out,
        &mut err,
        |pid, sig| {
            sent.push((pid, sig));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(status, 0);
    assert_eq!(sent, [(27, 9)]);
    assert_eq!(out.trim_ascii(), b"27");
    assert!(err.windows(6).any(|w| w == b"worker") && err.contains(&b'F'));
    assert_eq!(
        check(&f.0, &[b"-m", f.1.as_os_str().as_bytes()])
            .1
            .trim_ascii(),
        b"27"
    );
}
// A closed stdout loses the PIDs but keeps the verbose table and status 0.
#[test]
fn closed_stdout_keeps_the_table() {
    struct Closed;
    impl std::io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(9))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from_raw_os_error(9))
        }
    }
    let f = Fixture::new("closed");
    let file = f.1.join("tree/sub/file");
    let (_, _, table) = check(&f.0, &[b"-v", file.as_os_str().as_bytes()]);
    let mut err = vec![];
    let status = run(
        &f.0,
        &[b"-v", file.as_os_str().as_bytes()],
        &mut Closed,
        &mut err,
        |_, _| panic!("unexpected signal"),
    )
    .unwrap();
    assert_eq!((status, err), (0, table));
}
// psmisc 23.7 in the pinned image: under -v a label wider than 20 columns
// ends its line, and the row starts on the next one after 20 spaces.
#[test]
fn verbose_long_label_breaks_the_line() {
    let f = Fixture::new("label");
    let file = f.1.join("tree/sub/file");
    let name = file.as_os_str().as_bytes();
    assert!(name.len() >= 20);
    let (status, _, err) = check(&f.0, &[b"-v", name]);
    let mut expected = b"                     USER        PID ACCESS COMMAND\n".to_vec();
    expected.extend_from_slice(name);
    expected.extend_from_slice(b":\n                     runner    F.... worker\n");
    assert_eq!(status, 0);
    assert_eq!(String::from_utf8_lossy(&err), String::from_utf8_lossy(&expected));
}
struct Failing(std::io::ErrorKind);
impl std::io::Write for Failing {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(self.0.into())
    }
}
// A run with a failing stdout, and the stderr of the same run with a working one.
struct Outcome {
    status: u8,
    err: Vec<u8>,
    sent: Vec<(i32, i32)>,
    table: Vec<u8>,
}
fn with_stdout(name: &str, kind: std::io::ErrorKind, args: &[&[u8]]) -> Outcome {
    let f = Fixture::new(name);
    let file = f.1.join("tree/sub/file");
    let mut argv = args.to_vec();
    argv.push(file.as_os_str().as_bytes());
    let (mut err, mut sent) = (vec![], vec![]);
    let status = run(&f.0, &argv, &mut Failing(kind), &mut err, |pid, sig| {
        sent.push((pid, sig));
        Ok(())
    })
    .unwrap();
    let (mut out, mut table) = (vec![], vec![]);
    run(&f.0, &argv, &mut out, &mut table, |_, _| Ok(())).unwrap();
    Outcome {
        status,
        err,
        sent,
        table,
    }
}
// psmisc 23.7 ignores a reader that went away under an ignored SIGPIPE.
#[test]
fn gone_reader_keeps_status() {
    let o = with_stdout("gone", std::io::ErrorKind::BrokenPipe, &[]);
    assert_eq!((o.status, o.err), (0, o.table));
}
// A full disk loses the PIDs: report it once, after the table and the
// signals, with status 1.
#[test]
fn full_stdout_is_reported() {
    let o = with_stdout("full", std::io::ErrorKind::StorageFull, &[b"-vk"]);
    assert_eq!(o.status, 1);
    assert_eq!(o.sent, [(27, 9)]);
    let text = String::from_utf8(o.err).unwrap();
    assert!(text.contains("worker"), "{text}");
    assert!(
        text.ends_with("\nfuser: write error: No space left on device\n"),
        "{text}"
    );
    assert_eq!(text.matches("write error").count(), 1, "{text}");
}
#[path = "../../crates/bu-holds/socket_fixture.rs"]
mod socket_fixture;

#[test]
fn socket_namespaces() {
    let f = socket_fixture::sockets("tcp");
    assert_eq!(
        check(&f.0, &[b"-n", b"tcp", b"80"]),
        (0, b"    27".to_vec(), b"80/tcp:             \n".to_vec())
    );
    assert_eq!(
        check(&f.0, &[b"www/tcp", b"--namespace=udp", b"53"]).1,
        b"    27    27"
    );
    assert_eq!(check(&f.0, &[b"-n", b"udp", b"80"]), (1, vec![], vec![]));
    assert_eq!(check(&f.0, &[b"-n", b"tcp", b"443"]).0, 1);
    let (_, out, err) = check(&f.0, &[b"-vn", b"udp", b"datagram"]);
    assert_eq!(out, b"    27");
    assert!(err.ends_with(b"F.... worker\n"));
}

#[test]
fn socket_peer_and_signal() {
    let f = socket_fixture::sockets("peer");
    let mut sent = vec![];
    let s = run(
        &f.0,
        &[b"-skn", b"tcp", b",alias,443", b"43981,,secure"],
        &mut vec![],
        &mut vec![],
        |pid, sig| {
            sent.push((pid, sig));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((s, sent), (0, vec![(27, 9)]));
    assert_eq!(check(&f.0, &[b"-n", b"tcp", b"80,,443"]).0, 1);
}

#[test]
fn unresolved_service_keeps_valid_operands() {
    let f = socket_fixture::sockets("mixed");
    let (status, out, err) = check(&f.0, &[b"80/tcp", b"unassigned/tcp"]);
    assert_eq!((status, out.trim_ascii()), (0, b"27".as_slice()));
    assert!(err.starts_with(b"Cannot resolve local port unassigned:"));

    let mut sent = vec![];
    let status = run(
        &f.0,
        &[b"-kn", b"tcp", b"unassigned", b"80"],
        &mut vec![],
        &mut vec![],
        |pid, sig| {
            sent.push((pid, sig));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((status, sent), (0, vec![(27, 9)]));
}

#[test]
fn socket_inaccessible_and_invalid() {
    let f = socket_fixture::sockets("hidden");
    assert_eq!(check(&f.0, &[b"-kn", b"tcp", b"81"]), (1, vec![], vec![]));
    assert_eq!(
        check(&f.0, &[b"-kn", b"tcp", b"\xff"]),
        (
            1,
            vec![],
            b"Cannot resolve local port \xff: Servname not supported for ai_socktype\n".to_vec()
        )
    );
}
