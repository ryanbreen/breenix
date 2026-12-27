extern crate alloc;

#[path = "../kernel/src/fs/ufs/mounts_line.rs"]
mod mounts_line;

fn line(source: &[u8], dir: &[u8], options: &str) -> Vec<u8> {
    let mut out = Vec::new();
    mounts_line::push_mount_line(&mut out, source, dir, options).unwrap();
    out
}

#[test]
fn formats_plain_and_escaped_mounts() {
    let plain = line(b"//host/share", b"/mnt/share", "ro");
    assert_eq!(AsRef::<[u8]>::as_ref(&plain), b"//host/share /mnt/share ufs ro 0 0\n");
    let escaped = line(b"a b\tc\nd\\e", b"/a b\tc\nd\\e", "rw");
    assert_eq!(
        AsRef::<[u8]>::as_ref(&escaped),
        b"a\\040b\\011c\\012d\\134e /a\\040b\\011c\\012d\\134e ufs rw 0 0\n"
    );
}

#[test]
fn preserves_path_bytes_outside_the_four_escapes() {
    let line = line(b"//host/sh\xff are", b"/mnt/\xc3\xa9\xfe", "rw");
    assert_eq!(
        AsRef::<[u8]>::as_ref(&line),
        b"//host/sh\xff\\040are /mnt/\xc3\xa9\xfe ufs rw 0 0\n"
    );
}
