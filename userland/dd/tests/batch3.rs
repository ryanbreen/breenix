// Expected streams from bcapture, bytes-tar/golden/records.
use std::process::Command;

// Step 86
#[test]
fn trim_fixed_records() {
    let got = Command::new(env!("CARGO_BIN_EXE_dd"))
        .current_dir("../batteries/bytes-tar/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["if=fixed.dat", "cbs=8", "conv=unblock", "status=none"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "alpha\nbravo\ncharlie\ndelta\necho\nfoxtrot\n"
    );
}

#[test]
fn pad_across_reads() {
    let run = |size: &str| {
        Command::new(env!("CARGO_BIN_EXE_dd"))
            .current_dir("../batteries/bytes-tar/input")
            .args(["if=fixed.dat", "conv=block", "cbs=51", size, "status=none"])
            .output()
            .unwrap()
    };
    let small = run("bs=3");
    assert!(small.status.success());
    let mut padded = include_bytes!("../../batteries/bytes-tar/input/fixed.dat").to_vec();
    padded.resize(51, b' ');
    assert_eq!(small.stdout, padded);
}
