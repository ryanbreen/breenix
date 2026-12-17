use std::process::Command;

#[test]
fn short_help() {
    let help = Command::new(env!("CARGO_BIN_EXE_xz"))
        .arg("-h")
        .output()
        .unwrap();
    assert!(help.status.success(), "{help:?}");
    assert!(help.stdout.starts_with(b"Usage: xz "));
}

#[test]
fn short_memlimit() {
    let input = "suite/inputs/crc64.in";
    let decoded = Command::new(env!("CARGO_BIN_EXE_xz"))
        .args(["-M", "100MiB", "-dc", input])
        .output()
        .unwrap();
    assert!(decoded.status.success(), "{decoded:?}");
    assert_eq!(decoded.stdout, include_bytes!("../suite/golden/crc64.out"));

    let limited = Command::new(env!("CARGO_BIN_EXE_xz"))
        .args(["-dcM1MiB", input])
        .output()
        .unwrap();
    assert_eq!(limited.status.code(), Some(1));
    assert!(limited.stdout.is_empty());
    assert!(String::from_utf8_lossy(&limited.stderr).contains("Memory usage limit reached"));
}
