// Expected streams from bcapture, report-generator/golden/records.
use std::process::Command;

// Step 132
#[test]
fn double_space() {
    let got = Command::new(env!("CARGO_BIN_EXE_pr"))
        .current_dir("../batteries/report-generator/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-t", "-d", "-o", "4", "months.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(String::from_utf8(got.stdout).unwrap(),"    Mar 31\n\n    jan 31\n\n    Dec 31\n\n    Feb 28\n\n    OCT 31\n\n    may 31\n\n    Sep 30\n\n");
}

// Step 133
#[test]
fn separator_across() {
    let got = Command::new(env!("CARGO_BIN_EXE_pr"))
        .current_dir("../batteries/report-generator/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-t", "-a", "-3", "-s|", "versions.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "v1.10|v1.2|v1.9\nv2.0-rc1|v2.0|v1.10.1\nv10.0\n"
    );
}

// Step 134
#[test]
fn join_columns() {
    let got = Command::new(env!("CARGO_BIN_EXE_pr"))
        .current_dir("../batteries/report-generator/input")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .args(["-t", "--columns=2", "-W", "40", "-J", "sizes.txt"])
        .output()
        .unwrap();

    assert_eq!(got.status.code(), Some(0), "{:?}", got.stderr);
    assert_eq!(String::from_utf8(got.stderr).unwrap(), "");
    assert_eq!(
        String::from_utf8(got.stdout).unwrap(),
        "1.5G cache\t999K mail\n512 notes\t2T backup\n20K logo\t0 empty\n3M photos\n"
    );
}

// Captured with bcapture from coreutils 9.7-3 in the report-generator image.
#[test]
fn layout_tabs() {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_pr"))
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(["-t", "-e4", "-i8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"a\tb\tc\n        hello\n")
        .unwrap();
    let got = child.wait_with_output().unwrap();
    assert!(got.status.success());
    assert_eq!(got.stdout, b"a   b\tc\n\thello\n");
}

// Captured with bcapture from coreutils 9.7-3 in the report-generator image.
#[test]
fn layout_escapes() {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_pr"))
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(["-tv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"a\tb\x01c\n")
        .unwrap();
    let got = child.wait_with_output().unwrap();
    assert!(got.status.success());
    assert_eq!(got.stdout, b"a\tb\\001c\n");
}

// Captured with bcapture from coreutils 9.7-3 in the report-generator image.
#[test]
fn layout_pages() {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_pr"))
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(["--pages=2:3", "-l12", "-D", "DATE", "-h", "Notes"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"a\nb\nc\nd\ne\nf\ng\n")
        .unwrap();
    let got = child.wait_with_output().unwrap();
    assert!(got.status.success());
    assert_eq!(got.stdout,b"\n\nDATE                            Notes                             Page 2\n\n\nc\nd\n\n\n\n\n\n\n\nDATE                            Notes                             Page 3\n\n\ne\nf\n\n\n\n\n\n");
}
