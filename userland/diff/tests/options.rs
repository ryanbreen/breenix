use std::{fs, process::Command};

#[test]
fn numeric_context() {
    let root = std::env::temp_dir().join(format!("diff-context-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a"), "1\n2\n3\n4\n5\n6\n").unwrap();
    fs::write(root.join("b"), "1\n2\n3\n4\n5\n7\n").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_diff"))
            .current_dir(&root)
            .args(args)
            .args(["--label", "-1", "--label", "b", "a", "b"])
            .output()
            .unwrap()
            .stdout
    };
    assert_eq!(run(&["-10"]), b"6c6\n< 6\n---\n> 7\n");
    for flags in [&["-10", "-u"][..], &["-u", "-10"], &["-5u"]] {
        assert!(run(flags).starts_with(b"--- -1\n+++ b\n@@ -1,6 +1,6 @@"));
    }
    assert_eq!(run(&["-U1", "-u"]), run(&["-U3"]));
    assert_eq!(run(&["-ru2"]), run(&["-U2"]));
    assert_eq!(run(&["-u2p"]), run(&["-U2", "-p"]));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn changed_format() {
    let root = std::env::temp_dir().join(format!("diff-group-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a"), "1\n2\n3\n").unwrap();
    fs::write(root.join("b"), "2\n3\n4\n").unwrap();
    let r = Command::new(env!("CARGO_BIN_EXE_diff"))
        .current_dir(&root)
        .args([
            "--changed-group-format=%<",
            "--unchanged-group-format=",
            "a",
            "b",
        ])
        .output()
        .unwrap();
    assert_eq!(r.stdout, b"1\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_directory() {
    let root = std::env::temp_dir().join(format!("diff-dir-{}", std::process::id()));
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(root.join("d/f"), "1\n").unwrap();
    let run = |a: &str, b: &str| {
        Command::new(env!("CARGO_BIN_EXE_diff"))
            .current_dir(&root)
            .args(["-rN", a, b])
            .output()
            .unwrap()
    };
    let r = run("d", "absent");
    assert_eq!(r.status.code(), Some(1));
    assert!(r.stdout.ends_with(b"1d0\n< 1\n"));
    let missing = run("x", "y");
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(missing.stderr.split(|&b| b == b'\n').count(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recursive_file_headers() {
    let root = std::env::temp_dir().join(format!("diff-headers-{}", std::process::id()));
    for side in ["l", "r"] {
        fs::create_dir_all(root.join(side)).unwrap();
        fs::write(root.join(side).join("a b\nc"), side).unwrap();
    }
    for (flag, left, right) in [("-ru", "---", "+++"), ("-rc", "***", "---")] {
        let output = Command::new(env!("CARGO_BIN_EXE_diff"))
            .current_dir(&root)
            .args([flag, "l", "r"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let mut lines = output.stdout.split(|&b| b == b'\n').skip(1);
        for (prefix, side) in [(left, "l"), (right, "r")] {
            let header = format!("{prefix} \"{side}/a b\\nc\"\t");
            assert!(lines.next().unwrap().starts_with(header.as_bytes()));
        }
    }
    fs::remove_dir_all(root).unwrap();
}
