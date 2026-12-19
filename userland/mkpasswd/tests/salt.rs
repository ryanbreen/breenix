use std::process::Command;

#[test]
fn modular_salt_cannot_override_password_policy() {
    for options in [
        &["-S", "$6$x"][..],
        &["-m", "sha-512", "-S", "$5$abcdefgh"],
        &["-R", "100000", "-S", "$6$rounds=1000$abcdefgh"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_mkpasswd"))
            .args(options)
            .arg("fixture")
            .output()
            .unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{options:?}"
        );
    }
}
