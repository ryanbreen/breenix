use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

#[test]
fn default_source_preserves_raw_records() {
    // Multiple records force a draw. Check the permutation without assuming an order.
    let records = [b"\xff".as_slice(), b"a\nb", b"", b"\xff"];
    let result = Command::new(env!("CARGO_BIN_EXE_shuf"))
        .arg("-ez")
        .args(records.map(OsStr::from_bytes))
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let bytes = result.stdout.strip_suffix(&[0]).unwrap();
    let mut actual: Vec<_> = bytes.split(|&byte| byte == 0).collect();
    actual.sort_unstable();
    assert_eq!(actual, [b"".as_slice(), b"a\nb", b"\xff", b"\xff"]);
}
