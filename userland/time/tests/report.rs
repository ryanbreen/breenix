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

#[test]
fn interrupts() {
    for (script, code, message) in [
        (
            "kill -INT $PPID; kill -INT $$",
            130,
            "Command terminated by signal 2\nreport 0\n",
        ),
        (
            "trap 'exit 7' INT; kill -INT $PPID; kill -INT $$",
            7,
            "Command exited with non-zero status 7\nreport 7\n",
        ),
        (
            "kill -QUIT $PPID; exit 4",
            4,
            "Command exited with non-zero status 4\nreport 4\n",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_time"))
            .args(["-f", "report %x", "sh", "-c", script])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code));
        assert_eq!(out.stderr, message.as_bytes());
    }
}
