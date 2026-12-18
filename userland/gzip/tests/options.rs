use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Scratch(PathBuf);
impl Scratch {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gzip-{label}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn run(&self, args: &[&str]) -> Output {
        command(&self.0).args(args).output().unwrap()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_gzip"));
    cmd.current_dir(dir).env_remove("GZIP");
    cmd
}

#[test]
fn restore_confines_names_and_force_replaces_only_the_directory_entry() {
    let dir = Scratch::new("confined");
    let p = &dir.0;
    fs::create_dir(p.join("sub")).unwrap();
    fs::write(p.join("outside"), b"safe").unwrap();
    symlink("../outside", p.join("sub/outside")).unwrap();
    // RFC 1952 section 2.3.1, FNAME before a known DEFLATE body.
    let mut member = include_bytes!("../../zcat/suite/inputs/stdin.in").to_vec();
    member[3] = 8;
    member.splice(10..10, b"../../outside\0".iter().copied());
    fs::write(p.join("sub/data.gz"), &member).unwrap();
    let result = dir.run(&["-dfNk", "sub/data.gz"]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(p.join("outside")).unwrap(), b"safe");
    assert_eq!(
        fs::read(p.join("sub/outside")).unwrap(),
        include_bytes!("../../zcat/suite/golden/stdin.out")
    );
    assert_eq!(fs::read(p.join("sub/data.gz")).unwrap(), member);
}

#[test]
fn force_compresses_link_operands_and_recursive_entries_without_removing_targets() {
    let dir = Scratch::new("links");
    let p = &dir.0;
    let data = b"hello world hello world\n";
    fs::write(p.join("a"), data).unwrap();
    fs::File::open(p.join("a"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(12345))
        .unwrap();
    fs::create_dir(p.join("d")).unwrap();
    symlink("a", p.join("link")).unwrap();
    symlink("../a", p.join("d/l")).unwrap();
    let direct = dir.run(&["-f", "link"]);
    let recursive = dir.run(&["-rf", "d"]);
    for (result, link) in [(direct, "link"), (recursive, "d/l")] {
        assert!(result.status.success(), "{result:?}");
        assert!(result.stderr.is_empty());
        assert!(!p.join(link).exists());
        assert_eq!(fs::read(p.join("a")).unwrap(), data);
        let output = format!("{link}.gz");
        let compressed = fs::read(p.join(&output)).unwrap();
        assert_eq!(&compressed[4..8], &12345u32.to_le_bytes());
        assert_eq!(dir.run(&["-dc", &output]).stdout, data);
    }
}

#[test]
fn force_does_not_destroy_good_data_on_decode_failure_or_same_file() {
    let dir = Scratch::new("force");
    let p = &dir.0;
    fs::write(p.join("a"), b"preserve").unwrap();
    fs::write(p.join("a.gz"), b"\x1f\x8b\x08").unwrap();
    let bad = dir.run(&["-df", "a.gz"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stderr.ends_with(b"unexpected end of file\n"), "{bad:?}");
    assert_eq!(fs::read(p.join("a")).unwrap(), b"preserve");
    assert_eq!(fs::read(p.join("a.gz")).unwrap(), b"\x1f\x8b\x08");
    let saved = dir.run(&["-cN", "a"]);
    assert!(saved.status.success());
    fs::write(p.join("a.gz"), &saved.stdout).unwrap();
    fs::remove_file(p.join("a")).unwrap();
    fs::hard_link(p.join("a.gz"), p.join("a")).unwrap();
    assert!(!dir.run(&["-dfN", "a.gz"]).status.success());
    assert_eq!(fs::read(p.join("a.gz")).unwrap(), saved.stdout);
    assert_eq!(fs::read(p.join("a")).unwrap(), saved.stdout);
}

#[test]
fn long_options_accept_unique_prefixes_and_reject_ambiguous_ones() {
    let dir = Scratch::new("prefix");
    fs::write(dir.0.join("a"), b"hi").unwrap();
    let encoded = dir.run(&["--stdo", "a"]);
    assert!(encoded.status.success(), "{encoded:?}");
    fs::write(dir.0.join("t.gz"), encoded.stdout).unwrap();
    let decoded = dir.run(&["-c", "--dec", "t.gz"]);
    assert!(decoded.status.success(), "{decoded:?}");
    assert_eq!(decoded.stdout, b"hi");
    let suffix = dir.run(&["--suf=.x", "--ke", "a"]);
    assert!(suffix.status.success(), "{suffix:?}");
    assert!(dir.0.join("a.x").is_file());
    let ambiguous = dir.run(&["--ver", "a"]);
    assert_eq!(ambiguous.status.code(), Some(1));
    assert!(ambiguous.stderr.starts_with(
        b"gzip: option '--ver' is ambiguous; possibilities: '--verbose' '--version'\n"
    ));
    assert_eq!(fs::read(dir.0.join("a")).unwrap(), b"hi");
}

#[test]
fn environment_defaults_precede_explicit_level_and_name() {
    let dir = Scratch::new("env");
    fs::write(dir.0.join("f"), b"abc").unwrap();
    let run = |arg: &str| {
        command(&dir.0)
            .env("GZIP", "-1 -n")
            .args([arg, "f"])
            .output()
            .unwrap()
    };
    let defaults = run("-c");
    assert!(defaults.status.success());
    assert_eq!((defaults.stdout[3], defaults.stdout[8]), (0, 4));
    let explicit = run("-cN9");
    assert!(explicit.status.success());
    assert_eq!((explicit.stdout[3], explicit.stdout[8]), (8, 2));
    assert_eq!(&explicit.stdout[10..12], b"f\0");
}

#[test]
fn rsyncable_realigns_after_an_insertion() {
    let dir = Scratch::new("rsync");
    let source = include_bytes!("../suite/inputs/level1.in");
    let encode = |data: &[u8]| {
        fs::write(dir.0.join("f"), data).unwrap();
        let result = dir.run(&["-nc", "--rsyncable", "f"]);
        assert!(result.status.success(), "{:?}", result.stderr);
        result.stdout
    };
    let a = encode(source);
    let b = encode(&[b"insert".as_slice(), source].concat());
    // The gzip trailers change. Most of the preceding blocks should match.
    let shared = a[..a.len() - 8]
        .iter()
        .rev()
        .zip(b[..b.len() - 8].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    assert!(shared > a.len() / 2, "{shared} shared bytes in {}", a.len());
}

#[test]
fn informational_options_exit_before_opening_operands() {
    let dir = Scratch::new("info");
    for (arg, needle) in [
        ("-h", "--rsyncable"),
        ("--version", "gzip (Breenix Wonderland) "),
        ("-L", "SPDX-License-Identifier: MIT OR Apache-2.0\n"),
    ] {
        let output = dir.run(&[arg, "missing"]);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty());
        assert!(String::from_utf8(output.stdout).unwrap().contains(needle));
    }
}
