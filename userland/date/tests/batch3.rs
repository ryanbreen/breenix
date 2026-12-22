// Expected streams from bcapture, numbers-dates/golden/records.
use std::process::Command;

// Step 22
#[test]
fn invalid_calendar_date() {
    let got = Command::new(env!("CARGO_BIN_EXE_date"))
        .current_dir("../batteries/numbers-dates/input")
        .env("LC_ALL", "C.UTF-8")
        .env("TZ", "UTC")
        .args(["--debug", "-d", "2026-02-30", "+%F"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(),"date: parsed date part: (Y-M-D) 2026-02-30\ndate: input timezone: TZ=\"UTC\" environment value\ndate: warning: using midnight as starting time: 00:00:00\ndate: error: invalid date/time value:\ndate:     user provided time: '(Y-M-D) 2026-02-30 00:00:00'\ndate:        normalized time: '(Y-M-D) 2026-03-02 00:00:00'\ndate:                                       -- --\ndate:      possible reasons:\ndate:        invalid day/month combination;\ndate:        numeric values overflow;\ndate:        missing timezone\ndate: invalid date ‘2026-02-30’\n");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "");
}

#[test]
fn missing_zone_uses_utc() {
    let run = |zone: &str| {
        Command::new(env!("CARGO_BIN_EXE_date"))
            .env("TZ", "UTC")
            .args([
                "-d",
                &format!("TZ=\"{zone}\" 2026-05-05 09:00"),
                "+%F %R %z",
            ])
            .output()
            .unwrap()
    };
    let unknown = run("No/Such");
    assert!(unknown.status.success());
    assert_eq!(unknown.stdout, run("UTC").stdout);
}
