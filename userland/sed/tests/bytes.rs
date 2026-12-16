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
