//! What the pinned image cannot show for xzgrep: a GREP of several words, an
//! lz4 command, and messages whose text in 5.8.1 depends on its shell. The
//! reference also misses damage that follows an early match.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

/// alpha, bravo, and charlie, one to a line.
const LINES: &[u8] = include_bytes!("../suite/inputs/stdin.in");
/// 4 MiB of lines of 79 a's, which is more than a pipe holds.
const LONG: &[u8] = include_bytes!("long.xz");

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("xzgrep-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn run(&self, grep: &str, args: &[&str]) -> Output {
        let path = std::env::var("PATH").unwrap();
        Command::new(env!("CARGO_BIN_EXE_xzgrep"))
            .env("GREP", grep)
            .env("PATH", format!("{}:{path}", self.0.display()))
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
fn grep_variable_holds_words_and_no_shell_text() {
    let dir = Dir::new("words");
    fs::write(dir.0.join("a.xz"), LINES).unwrap();
    let out = dir.run(" grep  -F -c ", &["a", "a.xz"]);
    assert_eq!(out.stdout, b"3\n");
    let out = dir.run("grep -e $(echo>pwned);echo>pwned", &["zulu", "a.xz"]);
    assert_eq!(out.stdout, b"");
    assert!(!dir.0.join("pwned").exists());
}

#[test]
fn lz4_reads_the_file_from_standard_input() {
    let dir = Dir::new("lz4");
    fs::write(dir.0.join("x;y.lz4"), "packed bravo\n").unwrap();
    let missing = dir.run("/usr/bin/grep", &["bravo", "x;y.lz4"]);
    let stub = dir.0.join("lz4");
    fs::write(&stub, "#!/bin/sh\n[ \"$*\" = -dc ] && exec cat\n").unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let out = dir.run("/usr/bin/grep", &["-H", "bravo", "x;y.lz4"]);
    assert_eq!(out.stdout, b"x;y.lz4:packed bravo\n");
    assert_eq!(out.status.code(), Some(0));
    // A host with its own lz4 calls these bytes damaged instead.
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn damage_after_an_early_match_is_trouble() {
    let dir = Dir::new("late");
    fs::write(dir.0.join("long.xz"), LONG).unwrap();
    fs::write(dir.0.join("cut.xz"), [LONG, &LINES[..44]].concat()).unwrap();
    for option in ["-q", "-l", "-m1"] {
        let out = dir.run("", &[option, "a", "long.xz"]);
        assert_eq!(out.stderr, b"");
        assert_eq!(out.status.code(), Some(0));
        let out = dir.run("", &[option, "a", "cut.xz"]);
        assert_eq!(out.stderr, b"xz: cut.xz: Unexpected end of input\n");
        assert_eq!(out.status.code(), Some(2));
    }
}

#[test]
fn plain_data_need_not_end() {
    let mut endless = Command::new("yes").stdout(Stdio::piped()).spawn().unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_xzgrep"))
        .env_remove("GREP")
        .args(["-q", "y"])
        .stdin(endless.stdout.take().unwrap())
        .status()
        .unwrap();
    endless.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn missing_values_are_named() {
    let dir = Dir::new("missing");
    for (args, message) in [
        (
            &[][..],
            "xzgrep: Missing pattern; try 'xzgrep --help' for help\n",
        ),
        (&["-e"], "xzgrep: -e: option requires an argument\n"),
    ] {
        let out = dir.run("", args);
        assert_eq!(String::from_utf8(out.stderr).unwrap(), message);
        assert_eq!(out.status.code(), Some(2));
    }
}
