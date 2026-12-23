//! What xzdiff 5.8.1 refuses, and messages whose text there depends on its
//! shell: detached option values, options after operands, a compressed file
//! under a plain name, and a missing file.
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

/// alpha, bravo, and charlie, one to a line.
const LINES: &[u8] = include_bytes!("../../xzgrep/suite/inputs/stdin.in");

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("xzdiff-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.xz"), LINES).unwrap();
        fs::write(dir.join("packed"), LINES).unwrap();
        fs::write(dir.join("b"), "alpha\nBravo\ncharlie\n").unwrap();
        Self(dir)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_xzdiff"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn options_follow_operands_and_take_the_next_word() {
    let dir = Dir::new("options");
    let out = dir.run(&["a.xz", "-U", "0", "b", "--label", "x", "-L", "y"]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "--- x\n+++ y\n@@ -2 +2 @@\n-bravo\n+Bravo\n"
    );
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn compressed_data_is_expanded_under_any_name() {
    let dir = Dir::new("packed");
    assert_eq!(dir.run(&["a.xz", "packed"]).status.code(), Some(0));
    let out = dir.run(&["packed", "b"]);
    assert_eq!(out.stdout, b"2c2\n< bravo\n---\n> Bravo\n");
}

#[test]
fn missing_file_is_named_before_diff_starts() {
    let dir = Dir::new("missing");
    for args in [&["no.xz"][..], &["no.xz", "b"], &["a.xz", "no.xz"]] {
        let out = dir.run(args);
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "xzdiff: cannot open no.xz: No such file or directory\n"
        );
        assert_eq!(out.stdout, b"");
        assert_eq!(out.status.code(), Some(2));
    }
}
