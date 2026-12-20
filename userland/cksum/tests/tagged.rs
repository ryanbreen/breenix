use std::{fs, path::Path, process::Command};

#[test]
fn check_explicit_digest_lengths() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::write(dir.join("data"), b"abc").unwrap();
    fs::write(
        dir.join("list"),
        concat!(
        "MD5 (data) = 900150983cd24fb0d6963f7d28e17f72\n",
        "MD5-128 (data) = 900150983cd24fb0d6963f7d28e17f72\n",
        "SHA512-256 (data) = ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\n",
        "SHA512-256 (data) = ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39b\n",
    ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_cksum"))
        .current_dir(dir)
        .args(["-c", "list"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(out.stdout, b"data: OK\ndata: OK\ndata: OK\ndata: FAILED\n");
    assert_eq!(
        out.stderr,
        b"cksum: WARNING: 1 computed checksum did NOT match\n"
    );
}
