use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt, process::Command};

#[test]
fn raw_arguments_names_and_backup() {
    let dir = std::env::temp_dir().join(format!("sed-bytes-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let name = OsStr::from_bytes(b"in\xff");
    let original = b"\xe9 x\n\xffx\xe2\x82";
    fs::write(dir.join(name), original).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_sed"))
        .current_dir(&dir)
        .arg(OsStr::from_bytes(b"-i*.\xfe"))
        .arg(OsStr::from_bytes(b"-es/\xff/\x80/g;s/x/y/"))
        .arg(name)
        .output()
        .unwrap();
    let edited = fs::read(dir.join(name));
    let backup = fs::read(dir.join(OsStr::from_bytes(b"in\xff.\xfe")));
    fs::remove_dir_all(dir).unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(edited.unwrap(), b"\xe9 y\n\x80y\xe2\x82");
    assert_eq!(backup.unwrap(), original);
}

#[test]
fn byte_delimiters() {
    for (locale, script) in [
        ("C.UTF-8", b"s\xffa\xffb\xff".as_slice()),
        ("C.UTF-8", b"y\xffa\xffb\xff"),
        ("C", b"y\xe9a\xe9b\xe9"),
        ("C.UTF-8", b"\\\xffa\xffs/a/b/"),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sed"))
            .env("LC_ALL", locale)
            .arg(OsStr::from_bytes(script))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"a\n").unwrap();
        assert_eq!(child.wait_with_output().unwrap().stdout, b"b\n");
    }
}

#[test]
fn append_at_eof() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sed"))
        .args(["-e", "N;a foo", "-e", "P;D"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"a\nb\n").unwrap();
    assert_eq!(child.wait_with_output().unwrap().stdout, b"a\nb\nfoo\n");
}
