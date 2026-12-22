// Expected streams from bcapture, compare-merge/golden/records.
use std::process::Command;

// Step 143
#[test]
fn partial_deck() {
    let got = Command::new(env!("CARGO_BIN_EXE_shuf"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["--random-source=seed.bin", "-n", "5", "deck.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "8H\nAS\nTS\n4S\n4D\n"
    );
}

// Step 145
#[test]
fn range_with_recycled_draws() {
    let got = Command::new(env!("CARGO_BIN_EXE_shuf"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["--random-source=seed.bin", "-i", "1-10"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "3\n10\n1\n2\n8\n4\n5\n6\n7\n9\n"
    );
}
