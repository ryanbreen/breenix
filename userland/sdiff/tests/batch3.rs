// Expected streams from bcapture, compare-merge/golden/records.
use std::process::Command;

// Step 90
#[test]
fn expand_tabs() {
    let got = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-w", "30", "-t", "v1/Makefile", "v2/Makefile"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "count: src/ma    count: src/ma\n        cc -o |          cc -O\n"
    );
}

// Step 92
#[test]
fn ignore_blank_changes() {
    let got = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-W", "-B", "-w", "50", "v1/notes.txt", "v2/notes.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(),"Water  the beds\t      |\twater the beds\nturn the compost\tturn  the compost\n\nCheck the gate\t      |\n\t\t      >\tcheck the gate\n");
}

// Step 93
#[test]
fn ignore_expansion() {
    let got = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-Z", "-E", "-w", "50", "v1/notes.txt", "v2/notes.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(),"Water  the beds\t      |\twater the beds\nturn the compost      |\tturn  the compost\n\nCheck the gate\t      |\n\t\t      >\tcheck the gate\n");
}

// Step 94
#[test]
fn ignore_matching_changes() {
    let got = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "-I",
            "^#",
            "-s",
            "-w",
            "72",
            "v1/src/main.c",
            "v2/src/main.c",
        ])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(),"static int plots = 12;\t\t   |\tstatic int plots = 14;\nint main(void)\t\t\t   |\tint main(int argc, char **argv)\n    printf(\"plots: %d\\n\", count(   |\t    int open = argc > 1 ? atoi(a\n\t\t\t\t   >\t    printf(\"plots: %d\\n\", count(\n");
}

// Step 98
#[test]
fn custom_tab_width() {
    let got = Command::new(env!("CARGO_BIN_EXE_sdiff"))
        .current_dir("../batteries/compare-merge/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args([
            "--tabsize=4",
            "-t",
            "-w",
            "40",
            "v1/Makefile",
            "v2/Makefile",
        ])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(1), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "count: src/main.c     count: src/main.c\n    cc -o count sr |      cc -O2 -o coun\n"
    );
}
