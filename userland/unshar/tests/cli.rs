//! What the suite cannot hold: options where Wonderland follows the manual and
//! the reference does not, and errors in Wonderland's own words
//! (suite/README.md).
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("unshar-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, data: &str) {
        fs::write(self.0.join(name), data).unwrap();
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_unshar"))
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const TWO: &str = "mail\n#!/bin/sh\necho one\nexit 0\n-- \nme\n\n#!/bin/sh\necho two\nexit 0\n--\n";

#[test]
fn exit_0_splits_a_folder_of_archives() {
    let dir = Dir::new("exit");
    dir.write("folder", TWO);
    for option in ["-e", "--exit-0"] {
        let run = dir.run(&[option, "folder"]);
        assert_eq!(
            text(&run.stdout),
            "one\ntwo\nfolder:\nfolder:\n",
            "{option}"
        );
        assert_eq!(
            (run.status.code(), text(&run.stderr)),
            (Some(0), ""),
            "{option}"
        );
    }
    assert_eq!(text(&dir.run(&["folder"]).stdout), "one\nfolder:\n");
}

#[test]
fn debug_traces_the_shell() {
    let dir = Dir::new("debug");
    dir.write("one", ": x\necho \"$1\"\n");
    let run = dir.run(&["-D", "-c", "one"]);
    assert_eq!(text(&run.stdout), "-c\none:\n");
    assert!(text(&run.stderr).contains("+ echo -c\n"), "{run:?}");
}

#[test]
fn the_directory_needs_no_quoting_and_must_exist() {
    let dir = Dir::new("directory");
    dir.write("one", "#!/bin/sh\necho x > made\n");
    let odd = "a 'b' $(touch ran)";
    fs::create_dir(dir.0.join(odd)).unwrap();
    assert_eq!(dir.run(&["-d", odd, "one"]).status.code(), Some(0));
    assert_eq!(fs::read(dir.0.join(odd).join("made")).unwrap(), b"x\n");
    assert!(!dir.0.join("ran").exists());
    for (name, reason) in [
        ("no", "No such file or directory"),
        ("one", "Not a directory"),
    ] {
        let run = dir.run(&["-d", name, "one"]);
        assert_eq!(text(&run.stderr), format!("unshar: {name}: {reason}\n"));
        assert_eq!(run.status.code(), Some(4));
        assert!(!dir.0.join("made").exists());
    }
}

#[test]
fn an_archive_that_ends_early_is_no_fault() {
    let dir = Dir::new("early");
    dir.write(
        "one",
        &format!("#!/bin/sh\nexit 0\n{}", "# filler\n".repeat(100_000)),
    );
    let run = dir.run(&["one"]);
    assert_eq!((run.status.code(), text(&run.stderr)), (Some(0), ""));
}

#[test]
fn usage_errors() {
    let dir = Dir::new("usage");
    for (args, message) in [
        (&["-x"][..], "invalid option -- 'x'"),
        (&["--bogus"], "unrecognized option '--bogus'"),
        (&["-d"], "option requires an argument -- 'd'"),
        (
            &["-e", "-E", "x"],
            "the 'exit-0' and 'split-at' options conflict",
        ),
    ] {
        let run = dir.run(args);
        let expected = format!("unshar: {message}\nTry 'unshar --help' for more information.\n");
        assert_eq!(text(&run.stderr), expected, "{args:?}");
        assert_eq!(run.status.code(), Some(1), "{args:?}");
        assert!(run.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_and_version_go_to_standard_output() {
    let dir = Dir::new("help");
    for spelling in ["--help", "-h"] {
        let help = dir.run(&[spelling]);
        assert_eq!(help.status.code(), Some(0), "{spelling}");
        assert!(
            text(&help.stdout).starts_with("Usage: unshar "),
            "{spelling}"
        );
    }
    for spelling in ["--version", "-v"] {
        let version = dir.run(&[spelling]);
        assert_eq!(version.status.code(), Some(0), "{spelling}");
        let expected = concat!("unshar (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
        assert_eq!(text(&version.stdout), expected, "{spelling}");
    }
}
