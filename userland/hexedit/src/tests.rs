use super::*;
#[test]
fn save_overwrites_only_changed_bytes() {
    let path = std::env::temp_dir().join(format!("hexedit-{}", std::process::id()));
    let mut f = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(path).unwrap();
    f.write_all(b"a\xffbc").unwrap();
    let mut editor = Editor::new(b"a\xffbc".to_vec());
    editor.find(b"\xffb", false);
    editor.put(0x55);
    editor.save(&mut f).unwrap();
    f.rewind().unwrap();
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"aUbc");
    assert!(editor.changes.is_empty());
}

#[test]
fn extend_at_eof() {
    for initial in [b"ab".as_slice(), b""] {
        let mut e = Editor::new(initial.to_vec());
        for &b in b"XYZ" {
            e.put(b);
            e.seek(e.pos + 1);
        }
        assert_eq!(e.bytes, b"XYZ");
        assert!(!e.find(b"X", false));
    }
}

#[test]
fn preserve_external_append() {
    let path = std::env::temp_dir().join(format!("append-{}", std::process::id()));
    let mut f = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(path).unwrap();
    let mut editor = Editor::new(b"abc".to_vec());
    editor.put(b'X');
    f.write_all(b"abcmore").unwrap();
    editor.save(&mut f).unwrap();
    f.rewind().unwrap();
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"Xbcmore");
}
