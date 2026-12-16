use std::process::Command;

#[test]
fn portable_failure() {
    let out = Command::new(env!("CARGO_BIN_EXE_time"))
        .args(["-p", "sh", "-c", "exit 3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let report = String::from_utf8(out.stderr).unwrap();
    let labels: Vec<_> = report
        .lines()
        .map(|s| s.split_once(' ').unwrap().0)
        .collect();
    assert_eq!(labels, ["real", "user", "sys"]);
}
