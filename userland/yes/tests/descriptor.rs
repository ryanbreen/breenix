#![cfg(any(target_os = "linux", target_os = "macos"))]

#[test]
fn unwritable_stdout_reports_the_descriptor_error() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_yes"))
        .arg("--version")
        .stdout(std::io::pipe().unwrap().0)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        output.stderr,
        b"yes: The file descriptor is invalid (os error 9)\n"
    );
}
