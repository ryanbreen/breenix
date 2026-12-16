use std::{fs, process::Command};
#[test]
fn forward_does_not_insert_created_file_twice() {
    let root = std::env::temp_dir().join(format!("patch-new-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("f"), b"saved\n").unwrap();
    fs::write(
        root.join("delta"),
        b"--- /dev/null\n+++ b/f\n@@ -0,0 +1 @@\n+saved\n",
    )
    .unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_patch"))
        .current_dir(&root)
        .args(["-N", "-p1", "-i", "delta"])
        .output()
        .unwrap()
        .status;
    assert_eq!(fs::read(root.join("f")).unwrap(), b"saved\n");
    assert_eq!(status.code(), Some(1));
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn partial_git_patch_and_backup() {
    let root = std::env::temp_dir().join(format!("patch-files-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("f"), b"one\ntwo\n").unwrap();
    fs::write(root.join("change"),b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-one\n+changed\n@@ -2 +2 @@\n-wrong\n+new\n").unwrap();
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_patch"))
            .current_dir(&root)
            .args(["-p1", "-f", "-b", "-Vnumbered", "-i", "change"])
            .args(extra)
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(run(&["--dry-run"]), Some(1));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    assert_eq!(run(&[]), Some(1));
    assert_eq!(fs::read(root.join("f.~1~")).unwrap(), b"one\ntwo\n");
    assert_eq!(fs::read(root.join("f")).unwrap(), b"changed\ntwo\n");
    assert_eq!(
        fs::read(root.join("f.rej")).unwrap(),
        b"--- f\n+++ f\n@@ -2 +2 @@\n-wrong\n+new\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn git_metadata_between_edits() {
    let root = std::env::temp_dir().join(format!("patch-meta-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let edit = |f: &str| {
        format!("diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -1 +1 @@\n-old\n+new\n")
    };
    for mode in [
        "new file mode 120000",
        "new file mode 100644",
        "deleted file mode 100644",
    ] {
        for f in ["f", "z"] {
            fs::write(root.join(f), "old\n").unwrap();
        }
        fs::write(
            root.join("delta"),
            format!(
                "{}diff --git a/pkg/empty b/pkg/empty\n{mode}\n{}",
                edit("f"),
                edit("z")
            ),
        )
        .unwrap();
        let r = Command::new(env!("CARGO_BIN_EXE_patch"))
            .current_dir(&root)
            .args(["-p1", "-i", "delta"])
            .output()
            .unwrap();
        let unsupported = mode.ends_with("120000");
        for f in ["f", "z"] {
            assert_eq!(
                fs::read_to_string(root.join(f)).unwrap(),
                if unsupported { "old\n" } else { "new\n" }
            );
        }
        assert_eq!(r.status.code(), Some(if unsupported { 2 } else { 0 }));
        assert_eq!(
            root.join("pkg/empty").exists(),
            mode == "new file mode 100644"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_with_context() {
    let root = std::env::temp_dir().join(format!("patch-context-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("delta"),
        b"--- f\n+++ f\n@@ -1,3 +1,3 @@\n a\n-x\n+y\n c\n",
    )
    .unwrap();
    for (flag, expected) in [
        ("--merge", "a\n<<<<<<<\nb\n=======\ny\n>>>>>>>\nc\n"),
        (
            "--merge=diff3",
            "a\n<<<<<<<\nb\n|||||||\nx\n=======\ny\n>>>>>>>\nc\n",
        ),
        ("--merge=foo", "a\nb\nc\n"),
    ] {
        fs::write(root.join("f"), "a\nb\nc\n").unwrap();
        let r = Command::new(env!("CARGO_BIN_EXE_patch"))
            .current_dir(&root)
            .args([flag, "-i", "delta"])
            .output()
            .unwrap();
        assert_eq!(fs::read_to_string(root.join("f")).unwrap(), expected);
        assert_eq!(
            r.status.code(),
            Some(if flag.ends_with("foo") { 2 } else { 1 })
        );
    }
    fs::remove_dir_all(root).unwrap();
}
