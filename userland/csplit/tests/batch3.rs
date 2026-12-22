// Expected streams from bcapture, compare-merge/golden/records.
use std::process::Command;

// Step 131
#[test]
fn suffix_overrides_digits() {
    let dir = std::env::temp_dir().join(format!("suffix-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::copy(
        "../batteries/compare-merge/input/chapters.txt",
        dir.join("chapters.txt"),
    )
    .unwrap();
    let got = Command::new(env!("CARGO_BIN_EXE_csplit"))
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "-f",
            "ch",
            "-n",
            "3",
            "-b",
            "%02d.part",
            "chapters.txt",
            "/^Chapter 3/",
            "/^Chapter 5/",
        ])
        .output()
        .unwrap();
    let parts = ["ch00.part", "ch01.part", "ch02.part"].map(|s| std::fs::read(dir.join(s)));
    std::fs::remove_dir_all(dir).unwrap();
    let parts = parts.map(Result::unwrap);
    let sizes = parts
        .each_ref()
        .map(|part| format!("{}\n", part.len()))
        .concat();
    assert_eq!(sizes.as_bytes(), got.stdout);
    assert_eq!(
        parts.concat(),
        include_bytes!("../../batteries/compare-merge/input/chapters.txt")
    );
    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(), "65\n101\n64\n");
}
