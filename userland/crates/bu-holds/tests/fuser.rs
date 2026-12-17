//! Exercise the real devfs selection path without linking the syscall adapter.
#![cfg(target_os = "macos")]

#[path = "../../../fuser/src/command.rs"]
mod command;
#[path = "../fixture.rs"]
mod fixture;
use fixture::Fixture;

fn check(p: &bu_proc::Proc, args: &[&[u8]]) -> (u8, Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (vec![], vec![]);
    let status =
        command::run(p, args, &mut out, &mut err, |_| panic!("unexpected signal")).unwrap();
    (status, out, err)
}

#[test]
fn block_operand_never_selects_devfs() {
    let f = Fixture::new("block");
    std::os::unix::fs::symlink("/dev/null", f.0.process(27).join("fd/6")).unwrap();
    let (status, out, err) = check(&f.0, &[b"-km", b"/dev/disk0"]);
    assert_eq!(status, 1);
    assert!(out.is_empty() && err.starts_with(b"/dev/disk0:"));
}
