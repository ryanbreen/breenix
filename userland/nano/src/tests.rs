use super::*;
#[test]
fn character_deletion_and_undo_preserve_invalid_bytes() {
    let mut b = Buffer {
        data: b"a\xff\xc3\xa9".to_vec(),
        pos: 4,
        ..Buffer::default()
    };
    b.replace(b.prev()..b.pos, b"");
    assert_eq!(b.data, b"a\xff");
    b.undo(false);
    assert_eq!(b.data, b"a\xff\xc3\xa9");
    b.undo(true);
    assert_eq!(b.data, b"a\xff");
}
#[test]
fn restricted_writes_are_confined_to_the_original_file() {
    let dir = env::temp_dir().join(format!("nano-save-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let p = dir.join(OsStr::from_bytes(b"raw\xff"));
    let other = dir.join("other");
    fs::write(&other, b"keep").unwrap();
    let mut b = Buffer {
        data: b"text\xff".to_vec(),
        ..Buffer::default()
    };
    let o = Config {
        restricted: true,
        backup: true,
        ..Config::default()
    };
    assert!(b.save(&other, &o).is_err());
    b.save(&p, &o).unwrap();
    assert!(b.save(&other, &o).is_err());
    assert_eq!(fs::read(&p).unwrap(), b"text\xff\n");
    assert_eq!(fs::read(&other).unwrap(), b"keep");
    fs::remove_dir_all(dir).unwrap();
}
