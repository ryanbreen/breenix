//! What bzdiff 1.0.8 gets wrong or bcapture does not record: names that a
//! shell would split or run, detached option values, dash operands, damaged
//! data, and the answer to a wrong number of operands.
use std::{
    ffi::OsStr,
    fs::{self, File},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

/// alpha, bravo, and charlie, one to a line.
const LINES: &[u8] = include_bytes!("../../bzgrep/suite/inputs/stdin.in");

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bzdiff-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.bz2"), LINES).unwrap();
        fs::write(dir.join("b"), "alpha\nBravo\ncharlie\n").unwrap();
        Self(dir)
    }
    fn run(&self, args: &[&[u8]]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bzdiff"))
            .args(args.iter().map(|arg| OsStr::from_bytes(arg)))
            .current_dir(&self.0)
            .stdin(Stdio::from(File::open(self.0.join("a.bz2")).unwrap()))
            .output()
            .unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
const CHANGED: &[u8] = b"2c2\n< bravo\n---\n> Bravo\n";

#[test]
fn file_names_are_data() {
    let dir = Dir::new("names");
    let names: [&[u8]; 3] = [
        b"a\nw pwned\n;echo x >pwned;.bz2",
        b"b|$(echo x >pwned)&\\%s'\"",
        b"sp  ace.bz2",
    ];
    for name in names {
        fs::write(dir.0.join(OsStr::from_bytes(name)), LINES).unwrap();
        let out = dir.run(&[name, b"b"]);
        assert_eq!(out.stdout, CHANGED);
        assert_eq!(out.status.code(), Some(1));
        // Two streams, and so no temporary file named after either operand.
        assert_eq!(dir.run(&[name, b"a.bz2"]).status.code(), Some(0));
    }
    assert!(!dir.0.join("pwned").exists());
}

#[test]
fn detached_values_and_dash_operands() {
    let dir = Dir::new("values");
    let out = dir.run(&[b"-", b"b", b"-U", b"0", b"-L", b"x", b"-L", b"y"]);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "--- x\n+++ y\n@@ -2 +2 @@\n-bravo\n+Bravo\n"
    );
    let out = dir.run(&[b"b", b"-"]);
    assert_eq!(out.stdout, b"2c2\n< Bravo\n---\n> bravo\n");
    assert_eq!(dir.run(&[b"-", b"-"]).status.code(), Some(0));
}

#[test]
fn damaged_data_is_trouble() {
    let dir = Dir::new("damaged");
    fs::write(dir.0.join("cut.bz2"), &LINES[..30]).unwrap();
    let out = dir.run(&[b"cut.bz2", b"a.bz2"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        out.stderr,
        b"bzip2: cut.bz2: Compressed file ends unexpectedly\n"
    );
}

#[test]
fn wrong_operands_get_the_usage() {
    let dir = Dir::new("usage");
    let many: [&[u8]; 3] = [b"a.bz2", b"b", b"b"];
    for args in [&[][..], &many] {
        let out = dir.run(args);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stdout, b"Usage: bzdiff [diff_options] file [file]\n");
    }
}
