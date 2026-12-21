use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    process::Command,
};
#[test]
fn edit_publish_and_preserve_on_error() {
    let dir = std::env::temp_dir().join(format!("cron-edit-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let invoke = |editor: &str| {
        Command::new(env!("CARGO_BIN_EXE_crontab"))
            .args(["-e", "-c"])
            .arg(&dir)
            .env("VISUAL", editor)
            .output()
            .unwrap()
    };
    let ok = invoke("sh -c 'printf \"@daily date\\n\" > \"$1\"' sh");
    assert!(ok.status.success(), "{:?}", ok.stderr);
    let path = dir.join("crontab");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
    let failed = invoke("sh -c 'printf \"bad\\n\" > \"$1\"' sh");
    assert!(!failed.status.success());
    assert_eq!(fs::read(path).unwrap(), b"@daily date\n");
    let note = std::str::from_utf8(&failed.stderr).unwrap();
    let saved = note
        .lines()
        .find_map(|s| s.strip_prefix("crontab: edits saved in "))
        .unwrap();
    let saved = std::path::Path::new(saved);
    assert_eq!(fs::read(saved).unwrap(), b"bad\n");
    fs::remove_file(saved).unwrap();
    fs::remove_dir(saved.parent().unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn install_from_implicit_stdin() {
    use std::{io::Write, process::Stdio};
    let dir = std::env::temp_dir().join(format!("cron-stdin-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_crontab"))
        .arg("-c")
        .arg(&dir)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"@daily x\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(dir.join("crontab")).unwrap(), b"@daily x\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unchanged_edit_reports_it_and_uses_tmpdir() {
    // The editor's file lives under TMPDIR, as the reference's does, and an
    // unchanged edit says so on stderr and leaves the table as it was.
    let dir = std::env::temp_dir().join(format!("cron-same-{}", std::process::id()));
    let spool = dir.join("spool");
    let tmp = dir.join("tmp");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&spool).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&tmp).unwrap();
    let mut table = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(spool.join("crontab"))
        .unwrap();
    std::io::Write::write_all(&mut table, b"@daily x\n").unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_crontab"))
        .args(["-c"])
        .arg(&spool)
        .arg("-e")
        .env("TMPDIR", &tmp)
        .env(
            "VISUAL",
            "sh -c 'printf \"%s\\n\" \"$1\" > \"$0.seen\"' \"$PWD/editor\"",
        )
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(run.status.success(), "{:?}", run.stderr);
    assert_eq!(run.stderr, b"No modification made\n");
    assert!(run.stdout.is_empty());
    let seen = fs::read_to_string(dir.join("editor.seen")).unwrap();
    assert!(seen.starts_with(tmp.to_str().unwrap()), "{seen}");
    assert_eq!(fs::read(spool.join("crontab")).unwrap(), b"@daily x\n");
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn usage_errors_name_the_reference_condition() {
    for (args, line) in [
        (
            &["-l", "extra"][..],
            "no arguments permitted after this option",
        ),
        (&["-n"], "file name must be specified for replace"),
        (&["-e", "-r"], "only one operation permitted"),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_crontab"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8(run.stderr).unwrap();
        assert!(
            err.starts_with(&format!("crontab: usage error: {line}\nUsage: crontab ")),
            "{err}"
        );
    }
}
