use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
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
