use super::run;
#[path = "../../crates/bu-holds/fixture.rs"]
mod fixture;
use fixture::Fixture;
use std::os::unix::ffi::OsStrExt;
fn check(p: &bu_proc::Proc, args: &[&[u8]]) -> (u8, Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (vec![], vec![]);
    let status = run(p, args, &mut out, &mut err).unwrap();
    (status, out, err)
}
#[test]
fn cwd_bytes_and_partial_failure() {
    let f = Fixture::new("cwd");
    std::os::unix::fs::symlink(
        std::ffi::OsStr::from_bytes(b"/d\xff"),
        f.0.process(27).join("cwd"),
    )
    .unwrap();
    assert_eq!(
        check(&f.0, &[b"27", b"28"]),
        (
            1,
            b"27: /d\xff\n".to_vec(),
            b"28: No such process\n".to_vec()
        )
    );
}
