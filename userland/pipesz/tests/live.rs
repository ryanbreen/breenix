//! The built command when the program it runs cannot start. The reference
//! exits 127 here, which bcapture takes for a container failure, so the
//! suite cannot record these cases.
use std::process::Command;

fn pipesz(args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_pipesz")).args(args).output().unwrap();
    (output.status.code(), String::from_utf8(output.stderr).unwrap())
}

#[test]
fn a_missing_program_exits_127() {
    // Hosts without pipe sizes warn about the size first; the last line is
    // the one under test. With no size given, pipesz needs the maximum
    // before it runs anything.
    let mut cases = vec![(&["-s", "4096", "--", "/nonexistent"][..], "pipesz: failed to execute /nonexistent: No such file or directory")];
    if std::path::Path::new("/proc/sys/fs/pipe-max-size").exists() {
        cases.push((&["extra", "-g"], "pipesz: failed to execute extra: No such file or directory"));
    }
    for (args, line) in cases {
        let (status, err) = pipesz(args);
        assert_eq!(status, Some(127), "{args:?}");
        assert_eq!(err.lines().last(), Some(line), "{args:?}");
    }
}
