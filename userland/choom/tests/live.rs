//! The built command when the program it runs cannot start. The reference
//! exits 127 here, which bcapture takes for a container failure, so the
//! suite cannot record the case.
use std::{path::Path, process::Command};

#[test]
fn a_missing_program_exits_127() {
    // Raising choom's own adjustment needs the facility (hosts.tsv).
    if !Path::new("/proc/self/oom_score_adj").exists() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_choom"))
        .args(["-n", "300", "--", "/nonexistent"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127));
    assert_eq!(output.stdout, b"");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "choom: failed to execute /nonexistent: No such file or directory\n"
    );
}
