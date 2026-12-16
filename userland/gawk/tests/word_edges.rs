use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn ignorecase_uses_lowercase_for_text_comparisons() {
    let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
        .arg(r#"BEGIN {
            IGNORECASE=1
            print ("Σ"=="ς"), ("Σ"=="σ"), ("µ"=="μ"), index("5µm","μ")
        }"#)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, b"0 1 0 0\n");
}

#[test]
fn byte_mode_space_preserves_utf8_continuation_bytes() {
    let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
        .arg("-b")
        .arg(r#"BEGIN {
            s="à Å"
            print (s ~ /^\S\S \S\S$/)
            gsub(/\s+/, "_", s)
            print s
        }"#)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, "1\nà_Å\n".as_bytes());
}

#[test]
fn latin1_ignorecase_preserves_byte_offsets() {
    for flags in [vec![], vec!["-b"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
            .args(flags)
            .arg(r#"BEGIN{IGNORECASE=1; print ("\351"=="\311"), index("a\351","\311"), match("a\351",/\311/), RLENGTH}"#)
            .output().unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        assert_eq!(result.stdout, b"1 2 2 1\n");
    }
}

#[test]
fn malformed_names_are_written_verbatim() {
    for (flag, name) in [("-v", b"\xff=1".as_slice()), ("-l", b"\xff".as_slice())] {
        let result = Command::new(env!("CARGO_BIN_EXE_gawk"))
            .arg(flag)
            .arg(OsStr::from_bytes(name))
            .arg("BEGIN{}")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(
            result.stderr.windows(3).any(|s| s == b"\x60\xff'"),
            "{:?}",
            result.stderr
        );
    }
}
