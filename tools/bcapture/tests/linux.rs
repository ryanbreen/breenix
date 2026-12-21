use std::{fs, process::Command};

#[test]
fn linux_records_exact_image_and_preserves_native_environment() {
    let suite = tempfile::tempdir().unwrap();
    fs::write(
        suite.path().join("manifest.json"),
        r#"{"format":1,"program":"printenv","binary":"printenv","cases":[
        {"id":"native","source":"gnu","argv":["VALUE"],"env":{"VALUE":{"hex":"ff0a"}}}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .arg(suite.path())
        .status()
        .unwrap()
        .success());
    let golden = suite.path().join("golden");
    assert_eq!(fs::read(golden.join("native.out")).unwrap(), b"\xff\n\n");
    let image = Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}"])
        .arg(
            std::env::var_os("BCAPTURE_LINUX_IMAGE")
                .unwrap_or_else(|| "breenix-bcapture-linux".into()),
        )
        .output()
        .unwrap();
    assert!(image.status.success());
    let id = String::from_utf8(image.stdout).unwrap();
    let record = fs::read_to_string(golden.join("ORACLE")).unwrap();
    let prefix = format!("native\t{} printenv\tcoreutils ", id.trim());
    let package = record.strip_prefix(&prefix).unwrap().trim_end();
    assert_eq!(
        package.split('-').next().unwrap(),
        include_str!("../../../userland/COREUTILS-REFERENCE").trim()
    );
}

// btest and breplay close a case's stdout by handing the command a read-only
// descriptor, so write(2) fails with EBADF. The container backend must give
// the reference the same descriptor rather than refuse the case.
#[test]
fn closed_stdout_reaches_the_linux_reference() {
    let suite = tempfile::tempdir().unwrap();
    fs::write(
        suite.path().join("manifest.json"),
        r#"{"format":1,"program":"echo","binary":"echo","cases":[
        {"id":"closed","source":"gnu","argv":["hi"],"stdout_closed":true}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .arg(suite.path())
        .status()
        .unwrap()
        .success());
    let golden = suite.path().join("golden");
    assert_eq!(fs::read(golden.join("closed.out")).unwrap(), b"");
    assert_eq!(
        fs::read_to_string(golden.join("closed.err")).unwrap(),
        "{prog}: write error: Bad file descriptor\n"
    );
    assert_eq!(fs::read_to_string(golden.join("closed.status")).unwrap(), "1\n");
}

#[test]
fn recapture_keeps_manual_records_and_drops_stale_ones() {
    let suite = tempfile::tempdir().unwrap();
    fs::write(
        suite.path().join("manifest.json"),
        r#"{"format":1,"program":"printenv","binary":"printenv","cases":[
        {"id":"hand","source":"manual","argv":[]},
        {"id":"plain","source":"gnu","argv":["HOME"]}]}"#,
    )
    .unwrap();
    let golden = suite.path().join("golden");
    fs::create_dir(&golden).unwrap();
    let manual = "hand\tsha256:0 printenv manual: printenv (reason)\tcoreutils 9.7-3\n";
    fs::write(
        golden.join("ORACLE"),
        format!("gone\tsha256:0 printenv\tcoreutils 9.7-3\n{manual}"),
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .arg(suite.path())
        .status()
        .unwrap()
        .success());
    let record = fs::read_to_string(golden.join("ORACLE")).unwrap();
    let (first, rest) = record.split_once('\n').unwrap();
    assert_eq!(first, manual.trim_end(), "{record}");
    assert!(rest.starts_with("plain\tsha256:"), "{record}");
    assert_eq!(rest.lines().count(), 1, "{record}");
}

// btest runs a BTEST_UNPRIVILEGED case as an ordinary account and a
// BTEST_ACCOUNTS case with the fixture's account files. The reference gets
// the same: id reports a non-root user, and then the fixture's name for
// user 0.
#[test]
fn account_keys_reach_the_linux_reference() {
    let suite = tempfile::tempdir().unwrap();
    fs::create_dir(suite.path().join("fixtures")).unwrap();
    fs::write(
        suite.path().join("fixtures/accounts.json"),
        r#"{"entries":[{"kind":"directory","path":"etc"},
        {"kind":"file","path":"etc/passwd","text":"wonder:x:0:0::/:/bin/sh\n"},
        {"kind":"file","path":"etc/group","text":"land:x:0:\n"},
        {"kind":"file","path":"etc/shadow","mode":"0600","text":"wonder:*:20000::::::\n"}]}"#,
    )
    .unwrap();
    fs::write(
        suite.path().join("manifest.json"),
        r#"{"format":1,"program":"id","binary":"id","cases":[
        {"id":"unprivileged","source":"gnu","argv":["-u"],
         "env":{"BTEST_ROOT":"1","BTEST_UNPRIVILEGED":"1"}},
        {"id":"accounts","source":"gnu","argv":["-un"],"fixture":"accounts",
         "env":{"BTEST_ROOT":"1","BTEST_ACCOUNTS":"1"}}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--linux")
        .arg(suite.path())
        .status()
        .unwrap()
        .success());
    let golden = suite.path().join("golden");
    assert_eq!(fs::read_to_string(golden.join("unprivileged.out")).unwrap(), "65534\n");
    assert_eq!(fs::read_to_string(golden.join("accounts.out")).unwrap(), "wonder\n");
}
