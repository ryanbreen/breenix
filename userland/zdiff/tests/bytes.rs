use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn missing_label_keeps_option_bytes() {
    let output = Command::new(env!("CARGO_BIN_EXE_zdiff"))
        .arg(OsStr::from_bytes(b"-\xffL"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        output.stderr,
        b"zdiff: -\xffL: option requires an argument\n"
    );
}
