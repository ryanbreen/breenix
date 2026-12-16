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
#[test]
fn namespace_refusal() {
    let f = Fixture::new("tcp");
    assert_eq!(
        check(&f.0, &[b"-n", b"tcp", b"80"]),
        (
            1,
            vec![],
            b"fuser: missing /proc/net/tcp socket table with inode numbers\n".to_vec()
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
