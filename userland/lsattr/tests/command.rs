use std::process::Command;

// The usage line is this command's own, so the refusal is checked here
// rather than against a reference golden.
#[test]
fn an_unknown_option_prints_this_commands_usage() {
    let out = Command::new(env!("CARGO_BIN_EXE_lsattr")).args(["-q", "f"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "lsattr: invalid option -- 'q'\nUsage: lsattr [-RVadlpv] [FILE]...\n"
    );
}
