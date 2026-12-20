#![cfg(target_os = "linux")]

use std::{fs, process::Command};

#[test]
fn default_name_and_birth() {
    let dir = std::env::temp_dir().join(format!("stat-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let name = "a café";
    let path = dir.join(name);
    fs::write(&path, b"abc").unwrap();
    let run = |program: &str, args: &[&str]| {
        let output = Command::new(program)
            .current_dir(&dir)
            .env_clear()
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .args(args)
            .arg(name)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let default = run(env!("CARGO_BIN_EXE_stat"), &[]);
    let fields = run(env!("CARGO_BIN_EXE_stat"), &["-c", "%w\n%.9W"]);
    let expected = run("/usr/bin/stat", &["-c", "%w\n%.9W"]);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
    assert!(default.starts_with(b"  File: a caf\xc3\xa9\n  Size: 3 "));
    let birth = fields.split(|&b| b == b'\n').next().unwrap();
    assert!(default.ends_with(&[b" Birth: ", birth, b"\n"].concat()));
    assert_ne!(birth, b"-");
    assert_eq!(fields, expected);
}
