// Expected streams from bcapture, numbers-dates/golden/records.
use std::process::Command;

// Step 135
#[test]
fn transliterate_currencies() {
    let got = Command::new(env!("CARGO_BIN_EXE_iconv"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["-f", "UTF-8", "-t", "ASCII//TRANSLIT", "plain.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "Grusse aus Koln: cafe, naive, smorgasbord.\nEuro: 20 EUR, yen: JPY500.\n"
    );
}
