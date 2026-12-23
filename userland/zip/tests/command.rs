//! What the suite cannot capture: logs that hold the time, a named pipe, text
//! that names this program, prompts that the reference repeats without end,
//! failures that leave its own archives in another state, and refusals where it
//! loses files.
use std::{
    fs,
    io::Write,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
};

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zip-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zip"));
        cmd.env_remove("ZIPOPT").env_remove("ZIP");
        cmd.args(args).current_dir(&self.0);
        cmd
    }
    fn zip(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }
    fn answer(&self, args: &[&str], input: &str) -> Output {
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    }
    fn write(&self, name: &str, data: &[u8]) {
        fs::write(self.0.join(name), data).unwrap();
    }
    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
    fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }
    fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.0).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn a_log_holds_the_command_and_on_request_its_messages() {
    let dir = Scratch::new("log");
    dir.write("text", b"text\n");
    let lines = |name: &str| {
        text(&dir.read(name))
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(dir
        .zip(&["-X0", "-lf", "log", "a.zip", "text"])
        .status
        .success());
    let first = lines("log.log");
    assert!(first[1].starts_with("Zip log opened "), "{first:?}");
    assert_eq!(first[3], " -X0 -lf log a.zip text ");
    assert_eq!(first[4], "Total 1 entries (5 bytes)");
    assert!(first[5].starts_with("Done "));

    let args = ["-X0", "-lf", "log", "-la", "-li", "a.zip", "text"];
    assert!(dir.zip(&args).status.success());
    let both = lines("log.log");
    assert_eq!(both[..first.len()], first);
    assert!(both[first.len()..].contains(&"updating: text (stored 0%)".into()));
}

#[test]
fn a_named_pipe_is_read_only_on_request() {
    let dir = Scratch::new("fifo");
    let pipe = dir.0.join("pipe");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    let out = dir.zip(&["a.zip", "pipe"]);
    assert_eq!(out.status.code(), Some(12));
    assert!(text(&out.stdout).contains("ignoring FIFO (Named Pipe) - use -FI to read: pipe"));

    let writer = std::thread::spawn(move || fs::write(pipe, b"through a pipe\n"));
    let out = dir.zip(&["-0", "-FI", "a.zip", "pipe"]);
    writer.join().unwrap().unwrap();
    assert!(out.status.success());
    let archive = dir.read("a.zip");
    assert!(archive.windows(15).any(|w| w == b"through a pipe\n"));
}

#[test]
fn a_failed_test_keeps_the_archive_and_the_files() {
    let dir = Scratch::new("test");
    dir.write("a", b"first\n");
    dir.write("b", b"second\n");
    assert!(dir.zip(&["-q", "old.zip", "a"]).status.success());
    let old = dir.read("old.zip");
    for archive in ["old.zip", "new.zip"] {
        let out = dir.zip(&["-m", "-T", "-TT", "false", archive, "b"]);
        assert_eq!(out.status.code(), Some(8));
        assert_eq!(dir.read("b"), b"second\n");
    }
    assert_eq!(dir.read("old.zip"), old);
    assert!(!dir.exists("new.zip"));
}

#[test]
fn moving_keeps_a_file_that_changed_after_it_was_read() {
    let dir = Scratch::new("rotated");
    // The test command runs between the reading and the removal.
    for (change, left) in [
        ("mv log log.1 && echo second > log", &b"second\n"[..]),
        ("echo second >> log", b"first\nsecond\n"),
    ] {
        dir.write("log", b"first\n");
        dir.write("other", b"third\n");
        // The archive's name follows the command, and is a comment here.
        let test = format!("{change} #");
        let out = dir.zip(&["-m0", "-T", "-TT", &test, "a.zip", "log", "other"]);
        assert_eq!(out.status.code(), Some(18), "{change}");
        let said = "zip warning: could not delete log: changed after it was read";
        assert!(text(&out.stdout).contains(said), "{}", text(&out.stdout));
        assert_eq!(dir.read("log"), left);
        assert!(!dir.exists("other"));
        let made = dir.read("a.zip");
        assert!(made.windows(6).any(|w| w == b"first\n"));
        fs::remove_file(dir.0.join("a.zip")).unwrap();
    }
    // A link and its file can both go, in either order.
    for (link, file) in [("a", "b"), ("b", "a")] {
        dir.write(file, b"first\n");
        symlink(file, dir.0.join(link)).unwrap();
        assert!(dir.zip(&["-m", "both.zip", "a", "b"]).status.success());
        assert!(!dir.exists("a") && !dir.exists("b"));
        fs::remove_file(dir.0.join("both.zip")).unwrap();
    }
}

#[test]
fn moving_keeps_a_file_that_cannot_be_read() {
    let dir = Scratch::new("move");
    dir.write("a", b"first\n");
    dir.write("b", b"second\n");
    let b = dir.0.join("b");
    fs::set_permissions(&b, fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read(&b).is_ok() {
        // The superuser can read everything.
        return;
    }
    let out = dir.zip(&["-m", "-0", "a.zip", "a", "b"]);
    assert_eq!(out.status.code(), Some(18));
    // The archive holds the other file, which can go.
    assert!(dir.exists("b") && !dir.exists("a"));
    assert!(dir.read("a.zip").windows(6).any(|w| w == b"first\n"));
}

#[test]
fn volumes_join_into_the_whole_archive() {
    let dir = Scratch::new("volumes");
    let data: Vec<u8> = (0..200_000u32)
        .map(|n| (n.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    dir.write("data", &data);
    dir.write("text", b"text\n");
    assert!(dir
        .zip(&["-qX0", "whole.zip", "data", "text"])
        .status
        .success());
    let split = ["-qX0", "-s", "64k", "split.zip", "data", "text"];
    assert!(dir.zip(&split).status.success());
    assert_eq!(dir.read("split.z01").len(), 65536);
    assert!(dir.exists("split.z03"));
    let join = ["-q", "-s", "0", "split.zip", "--out", "joined.zip"];
    assert!(dir.zip(&join).status.success());
    assert!(dir.read("joined.zip") == dir.read("whole.zip"));

    fs::remove_file(dir.0.join("split.z02")).unwrap();
    fs::remove_file(dir.0.join("joined.zip")).unwrap();
    assert_eq!(dir.zip(&join).status.code(), Some(18));
    assert!(!dir.exists("joined.zip"));
}

#[test]
fn salvage_reads_what_is_left() {
    let dir = Scratch::new("salvage");
    dir.write("a", b"first\n");
    dir.write("b", b"second\n");
    assert!(dir.zip(&["-qX0", "two.zip", "a", "b"]).status.success());
    let two = dir.read("two.zip");
    // Each entry has 31 bytes in front of its data.
    let (first, second) = (31 + 6, 31 + 6 + 31 + 7);
    for (cut, answer, whole) in [
        (second, "y\n", second),
        (second, "n\n", second),
        (second - 1, "", first),
    ] {
        dir.write("cut.zip", &two[..cut]);
        let out = dir.answer(&["-FF", "cut.zip", "--out", "out.zip"], answer);
        assert!(out.status.success(), "{}", text(&out.stdout));
        let lost = text(&out.stdout).contains("could not find split: cut.z01");
        assert_eq!(lost, answer == "n\n");
        let made = dir.read("out.zip");
        assert_eq!(made[..whole], two[..whole]);
        assert_eq!(made[whole..whole + 4], *b"PK\x01\x02");
    }
}

#[test]
fn information_about_the_program() {
    let dir = Scratch::new("about");
    let shown = |option: &str| {
        let out = dir.zip(&[option]);
        assert!(out.status.success() && out.stderr.is_empty(), "{option}");
        text(&out.stdout)
    };
    assert!(shown("-so").contains(" TT  unzip-command       req   "));
    assert!(shown("-h2").contains("Patterns:\n"));
    for option in ["-h", "-H", "--help"] {
        assert_eq!(shown(option), include_str!("help.txt"));
    }
    let version = concat!("zip (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(shown("--version"), version);
    let features = "Methods: store, deflate, and bzip2\nZIP64 and split archives: yes\n\
                    Encryption: no\nZIPOPT: [none]\nZIP: [none]\n";
    assert_eq!(shown("-v"), [version, features].concat());
    assert!(shown("-L").contains("MIT"));
    let out = dir.zip(&["-sc", "-X", "a.zip", "text"]);
    assert_eq!(out.status.code(), Some(9));
    assert!(text(&out.stdout).starts_with("command line:\n'zip'  '-sc'"));
}

/// Data for three volumes of 64k.
fn large() -> Vec<u8> {
    (0..150_000u32).map(|n| (n / 7) as u8).collect()
}

#[test]
fn an_archive_never_replaces_its_own_input() {
    let dir = Scratch::new("overlap");
    dir.write("backup.z01", b"first\n");
    dir.write("payload", &large());
    for remove in ["-m", "-q"] {
        let args = [
            "-0",
            remove,
            "-s",
            "64k",
            "backup.zip",
            "backup.z01",
            "payload",
        ];
        assert_eq!(dir.zip(&args).status.code(), Some(15));
        assert_eq!(dir.names(), ["backup.z01", "payload"]);
        assert_eq!(dir.read("backup.z01"), b"first\n");
    }
    // An input that is left out counts too.
    let args = ["-0", "-s", "64k", "backup.zip", "backup.z01", "payload"];
    let args = [&args[..], &["-x", "backup.z01"]].concat();
    assert_eq!(dir.zip(&args).status.code(), Some(15));
    assert_eq!(dir.read("backup.z01"), b"first\n");
    // Another spelling of the new archive's name hides that it is an input.
    dir.write("a", b"first\n");
    assert!(dir.zip(&["-q", "base.zip", "a"]).status.success());
    dir.write("out.zip", b"second\n");
    let args = ["-m", "base.zip", "out.zip", "-O", "./out.zip"];
    assert_eq!(dir.zip(&args).status.code(), Some(15));
    assert_eq!(dir.read("out.zip"), b"second\n");
    // The last volume would have the first one's name.
    fs::remove_file(dir.0.join("backup.z01")).unwrap();
    let args = ["-0", "-m", "-s", "64k", "backup.z01", "payload"];
    assert_eq!(dir.zip(&args).status.code(), Some(15));
    assert!(dir.exists("payload") && !dir.exists("backup.z01"));
    // So would this one where the file system takes both names for one.
    dir.write("probe.Z01", b"");
    let same = dir.exists("probe.z01");
    let args = ["-0", "-m", "-s", "64k", "backup.Z01", "payload"];
    let out = dir.zip(&args);
    assert_eq!(out.status.code(), Some(if same { 15 } else { 0 }));
    assert_eq!(dir.exists("payload"), same);
    assert_eq!(dir.exists("backup.Z01"), !same);
    assert_eq!(dir.exists("backup.z02"), !same);
}

#[test]
fn moving_never_deletes_the_new_archive() {
    let dir = Scratch::new("own");
    dir.write("original", b"first\n");
    assert!(dir.zip(&["-q", "base.zip", "original"]).status.success());
    let base = dir.read("base.zip");
    // With -y the link is a file of its own, and the archive takes its place.
    for args in [
        &["-my0", "current.zip", "./current.zip", "report"][..],
        &["-myr0", "current.zip", ".", "-i", "current.zip", "report"],
    ] {
        dir.write("report", b"second\n");
        symlink("base.zip", dir.0.join("current.zip")).unwrap();
        let out = dir.zip(args);
        assert!(out.status.success(), "{}", text(&out.stdout));
        assert_eq!(dir.names(), ["base.zip", "current.zip", "original"]);
        assert_eq!(dir.read("base.zip"), base);
        let made = dir.read("current.zip");
        assert!(made.windows(7).any(|w| w == b"second\n"));
        fs::remove_file(dir.0.join("current.zip")).unwrap();
    }
}

#[test]
fn an_archive_is_never_its_own_temporary_file() {
    let dir = Scratch::new("reserved");
    dir.write("report", b"first\n");
    // The shell's process becomes zip's, so $$ is the number in the name.
    for name in [".zip-", ".ZIP-"] {
        for split in ["0", "64k"] {
            let script = format!("exec \"$0\" -m -s {split} {name}$$ report");
            let out = Command::new("/bin/sh")
                .args(["-c", &script, env!("CARGO_BIN_EXE_zip")])
                .current_dir(&dir.0)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(15), "{name} {split}");
            assert_eq!(dir.names(), ["report"]);
        }
    }
}

#[test]
fn a_volume_that_cannot_be_placed_leaves_the_others_alone() {
    let dir = Scratch::new("blocked");
    dir.write("big", &large());
    dir.write("archive.z01", b"earlier\n");
    fs::create_dir(dir.0.join("archive.z02")).unwrap();
    let args = ["-0", "-m", "-s", "64k", "archive.zip", "big"];
    assert_eq!(dir.zip(&args).status.code(), Some(15));
    assert_eq!(dir.read("archive.z01"), b"earlier\n");
    assert_eq!(dir.names(), ["archive.z01", "archive.z02", "big"]);

    fs::remove_dir(dir.0.join("archive.z02")).unwrap();
    assert!(dir.zip(&args).status.success());
    assert_eq!(dir.names(), ["archive.z01", "archive.z02", "archive.zip"]);
    assert_eq!(dir.read("archive.z01").len(), 65536);
}

#[test]
fn a_new_archive_never_replaces_the_one_it_reads() {
    let dir = Scratch::new("alias");
    dir.write("a", b"first\n");
    dir.write("b", &large());
    assert!(dir.zip(&["-q0", "base.zip", "a", "b"]).status.success());
    let base = dir.read("base.zip");
    symlink("base.zip", dir.0.join("link.zip")).unwrap();
    for out in ["./base.zip", "link.zip"] {
        let args = ["-U", "base.zip", "a", "-O", out];
        assert_eq!(dir.zip(&args).status.code(), Some(16), "{out}");
        assert_eq!(dir.read("base.zip"), base);
    }
    let args = ["-q0", "-s", "64k", "split.zip", "a", "b"];
    assert!(dir.zip(&args).status.success());
    let first = dir.read("split.z01");
    for args in [
        ["-s", "0", "split.zip", "-O", "split.z01"],
        ["-s", "64k", "split.zip", "-O", "split.other"],
    ] {
        assert_eq!(dir.zip(&args).status.code(), Some(15));
        assert_eq!(dir.read("split.z01"), first);
    }
    // A link can hold the place of a volume.
    fs::rename(dir.0.join("split.z01"), dir.0.join("first")).unwrap();
    symlink("first", dir.0.join("split.z01")).unwrap();
    let args = ["-s", "0", "split.zip", "-O", "split.z01"];
    assert_eq!(dir.zip(&args).status.code(), Some(15));
    let args = ["-s", "0", "split.zip", "-O", "joined.zip"];
    assert!(dir.zip(&args).status.success());
}

#[test]
fn a_test_command_reads_every_new_volume() {
    let dir = Scratch::new("tester");
    dir.write("big", &large());
    let zip = env!("CARGO_BIN_EXE_zip");
    let join = format!("'{zip}' -q -s 0 {{}} -O joined.zip");
    let args = [
        "-X0", "-m", "-T", "-TT", &join, "-s", "64k", "new.zip", "big",
    ];
    let out = dir.zip(&args);
    assert!(out.status.success(), "{}", text(&out.stdout));
    assert_eq!(dir.names(), ["joined.zip", "new.z01", "new.z02", "new.zip"]);
    assert!(dir
        .read("joined.zip")
        .windows(1000)
        .any(|w| w == &large()[..1000]));
}
