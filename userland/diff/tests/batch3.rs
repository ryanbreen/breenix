// Expected streams from bcapture, compare-merge/golden/records.
use std::process::Command;

// Step 5
#[test]
fn context_dates() {
    let dir = std::env::temp_dir().join(format!("context-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    for sub in ["v1", "v2"] {
        std::fs::create_dir(dir.join(sub)).unwrap();
        let file = dir.join(sub).join("Makefile");
        std::fs::copy(
            format!("../batteries/compare-merge/input/{sub}/Makefile"),
            &file,
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1767225600))
            .unwrap();
    }
    let got = Command::new(env!("CARGO_BIN_EXE_diff"))
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-c", "v1/Makefile", "v2/Makefile"])
        .output()
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(),"*** v1/Makefile\tThu Jan  1 00:00:00 2026\n--- v2/Makefile\tThu Jan  1 00:00:00 2026\n***************\n*** 1,2 ****\n  count: src/main.c\n! \tcc -o count src/main.c\n--- 1,2 ----\n  count: src/main.c\n! \tcc -O2 -o count src/main.c\n");
}
