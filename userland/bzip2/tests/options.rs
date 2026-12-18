use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bzip2"));
    cmd.env_remove("BZIP2").env_remove("BZIP");
    cmd
}

#[test]
fn version_and_license_identify_this_implementation() {
    for arg in ["-V", "--version", "-L", "--license"] {
        let out = command().arg(arg).output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty());
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("(Breenix Wonderland)") && text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.contains("SPDX-License-Identifier: MIT OR Apache-2.0\n"));
    }
}

#[test]
fn force_replays_the_probe_on_a_pipe() {
    // bzip2 manual §2.4 requires unmodified bytes for a bad signature.
    let mut child = command()
        .arg("-fdc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let data = b"BZh0\xff\0end";
    child.stdin.take().unwrap().write_all(data).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, data);
}

#[test]
fn force_breaks_links_only_after_success() {
    let dir = std::env::temp_dir().join(format!("bzip2-links-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = || {
        command()
            .current_dir(&dir)
            .args(["-fd", "x.bz2"])
            .output()
            .unwrap()
    };
    let input = dir.join("x.bz2");
    let other = dir.join("other");
    let output = dir.join("x");
    fs::write(&input, b"BZh9").unwrap();
    fs::hard_link(&input, &other).unwrap();
    fs::write(&output, b"keep").unwrap();
    let failed = run();
    let retained = fs::read(&output).unwrap();
    fs::write(&input, b"plain").unwrap();
    let success = run();
    let result = (
        input.exists(),
        fs::read(&other).unwrap(),
        fs::read(&output).unwrap(),
    );
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(failed.status.code(), Some(2));
    assert_eq!(retained, b"keep");
    assert!(success.status.success());
    assert_eq!(result, (false, b"plain".to_vec(), b"plain".to_vec()));
}

#[test]
fn verbose_encoder_counts_the_bytes_it_wrote() {
    let mut child = command()
        .arg("-vvc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"abc\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("block 1: crc = 0xad6755d6"));
    assert!(text.ends_with(&format!("4 in, {} out.\n", out.stdout.len())));
}
