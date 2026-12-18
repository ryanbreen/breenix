use std::process::Command;

#[test]
fn copyright_states_the_license() {
    for option in ["-C", "--copyright"] {
        let out = Command::new(env!("CARGO_BIN_EXE_gawk"))
            .arg(option)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.starts_with("Breenix Wonderland gawk\n"), "{text}");
        assert!(text.contains("SPDX-License-Identifier: MIT OR Apache-2.0\n"));
    }
}
