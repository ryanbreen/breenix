use std::{fs, process::Command};

#[test]
fn linux_stat_reports_fixture_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = tmp.path();
    fs::create_dir(suite.join("fixtures")).unwrap();
    fs::write(
        suite.join("fixtures/tree.json"),
        r#"{"entries":[
        {"kind":"file","path":"item","mode":"0640","mtime":123456789}]}"#,
    )
    .unwrap();
    fs::write(
        suite.join("manifest.json"),
        r#"{"format":1,"program":"stat","binary":"stat","cases":[
        {"id":"metadata","source":"gnu","argv":["-c","%a %Y","item"],"fixture":"tree"}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--debian")
        .arg(suite)
        .status()
        .unwrap()
        .success());
    assert_eq!(
        fs::read(suite.join("golden/metadata.out")).unwrap(),
        b"640 123456789\n"
    );
    let record = fs::read_to_string(suite.join("golden/ORACLE")).unwrap();
    assert!(record.contains("debian@sha256:") && record.contains("stat (GNU coreutils) "));
}

#[test]
fn writable_fixture_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let suite = tmp.path();
    fs::create_dir(suite.join("fixtures")).unwrap();
    fs::write(
        suite.join("fixtures/tree.json"),
        r#"{"entries":[{"kind":"file","path":"f","hex":"61"}]}"#,
    )
    .unwrap();
    fs::write(
        suite.join("manifest.json"),
        r#"{"format":1,"program":"cp","binary":"cp","cases":[
        {"id":"copy","source":"gnu","argv":["-v","f","g"],"fixture":"tree"}]}"#,
    )
    .unwrap();
    assert!(Command::new(env!("CARGO_BIN_EXE_bcapture"))
        .arg("--debian")
        .arg(suite)
        .status()
        .unwrap()
        .success());
    assert_eq!(fs::read(suite.join("golden/copy.status")).unwrap(), b"0\n");
    assert_eq!(
        fs::read(suite.join("golden/copy.out")).unwrap(),
        b"'f' -> 'g'\n"
    );
}
