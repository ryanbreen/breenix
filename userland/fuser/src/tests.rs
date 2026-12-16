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

#[cfg(target_os = "macos")]
#[test]
fn block_operand_never_selects_devfs() {
    let f = Fixture::new("block");
    std::os::unix::fs::symlink("/dev/null", f.0.process(27).join("fd/6")).unwrap();
    let (status, out, err) = check(&f.0, &[b"-km", b"/dev/disk0"]);
    assert_eq!(status, 1);
    assert!(out.is_empty() && err.starts_with(b"/dev/disk0:"));
}
