// Expected streams from bcapture, report-generator/golden/records.
use std::process::Command;

// Step 22
#[test]
fn decimal_point_in_c_locale() {
    let got = Command::new(env!("CARGO_BIN_EXE_sort"))
        .current_dir("../batteries/report-generator/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-t,", "-k4,4n", "-k2", "--debug"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(),"sort: text ordering performed using simple byte comparison\nsort: numbers use '.' as a decimal point in this locale\n");
}
