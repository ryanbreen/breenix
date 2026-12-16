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
