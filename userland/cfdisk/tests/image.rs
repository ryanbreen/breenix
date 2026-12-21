use std::{
    fs::{self, File},
    io::Write,
    os::unix::ffi::OsStrExt,
    process::{Command, Stdio},
};

#[test]
fn edits_need_uppercase_write_and_confirmation() {
    let root = std::env::temp_dir().join(format!("cfdisk-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    // APFS rejects filenames containing a non-UTF-8 byte before cfdisk starts.
    let name: &[u8] = if cfg!(target_os = "macos") {
        b"disk"
    } else {
        b"disk\xff"
    };
    let image = root.join(std::ffi::OsStr::from_bytes(name));
    File::create(&image).unwrap().set_len(4096).unwrap();
    let drive = |args: &[&str], keys: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cfdisk"))
            .args(args)
            .arg(&image)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(keys).unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(drive(&["-z"], b"d\nn1K\nwyes\nWno\nq").status.success());
    assert_eq!(fs::read(&image).unwrap(), [0; 4096]);
    assert!(drive(&["-z"], b"d\nn1K\nbt82\nWyes\nq").status.success());
    let before = fs::read(&image).unwrap();
    let table = bu_part::Table::load(&mut File::open(&image).unwrap())
        .unwrap()
        .unwrap();
    let part = table.slots[0].as_ref().unwrap();
    assert_eq!(
        (part.start, part.size, part.boot, part.kind.as_str()),
        (1, 2, true, "82")
    );
    assert!(!drive(&["-r"], b"dWyes\nq").status.success());
    assert_eq!(fs::read(&image).unwrap(), before);
    fs::remove_file(image).unwrap();
    fs::remove_dir(root).unwrap();
}
