// Expected streams from bcapture, compare-merge/golden/records.
use std::process::Command;

// Step 79
#[test]
fn overlapping_edits() {
    let got = Command::new(env!("CARGO_BIN_EXE_diff3"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-X", "clash.txt", "base.txt", "mine.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "3c\nTHREE\n.\n");
}

// Step 82
#[test]
fn write_and_quit() {
    let got = Command::new(env!("CARGO_BIN_EXE_diff3"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-i", "-e", "mine.txt", "base.txt", "yours.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "5c\nFIVE\n.\n0a\nzero\n.\nw\nq\n"
    );
}

#[test]
fn strip_cr_before_merge() {
    let result = Command::new(env!("CARGO_BIN_EXE_diff3"))
        .current_dir("../batteries/compare-merge/input")
        .args([
            "--strip-trailing-cr",
            "-m",
            "mine.txt",
            "base.txt",
            "yours.txt",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout.iter().filter(|&&c| c == b'\n').count(), 9);
}
