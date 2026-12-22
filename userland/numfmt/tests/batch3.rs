// Expected streams from bcapture, numbers-dates/golden/records.
use std::process::Command;

// Step 35
#[test]
fn zero_pad_precision() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--format=%08.2f", "3.14159", "2.5"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "00003.15\n00002.50\n"
    );
}

// Step 36
#[test]
fn pad_scaled_number() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--format=[%10f]", "--to=si", "12345"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "[       13k]\n");
}

// Step 37
#[test]
fn left_align() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--format=%-10f|", "42"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "42        |\n");
}

// Step 39
#[test]
fn round_small_fields() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["-d,", "--header", "--field=2,3", "--to=si", "--round=up"])
        .stdin(std::fs::File::open("../batteries/numbers-dates/input/readings.txt").unwrap())
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "sensor,bytes,rate\nA,1.1k,0\nB,1.6M,13\nC,999,3\nD,1.1G,0\nE,5.0G,250\n"
    );
}

// Step 48
#[test]
fn grouping_in_c_utf8() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--grouping", "1234567"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "1234567\n");
}

// Step 50
#[test]
fn debug_valid_input() {
    let got = Command::new(env!("CARGO_BIN_EXE_numfmt"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--debug", "--to=si", "999"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "999\n");
}
