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

#[test]
fn save_replaces_target_without_modifying_old_inode() {
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let dir = env::temp_dir().join(format!("nano-link-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let p = dir.join("doc");
    let link = dir.join("link");
    fs::write(&p, b"old").unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
    symlink("doc", &link).unwrap();
    let mut old = fs::File::open(&p).unwrap();
    let o = Config::default();
    let mut b = Buffer::open(link.clone(), &o).unwrap();
    b.insert(b"new");
    b.save(&link, &o).unwrap();
    let mut original = vec![];
    old.read_to_end(&mut original).unwrap();
    let meta = fs::metadata(&p).unwrap();
    assert!(link.is_symlink());
    assert_eq!(meta.mode() & 0o777, 0o640);
    assert_eq!(meta.uid(), old.metadata().unwrap().uid());
    assert_eq!(fs::read(&p).unwrap(), b"newold\n");
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(original, b"old");
}

fn keys(b: &mut Buffer, o: &Config, input: &[u8]) -> bool {
    let mut shared = Shared::default();
    let mut e = Editor {
        o,
        b,
        shared: &mut shared,
        mode: Mode::Edit,
        prompt: vec![],
        status: String::new(),
        meta: false,
        chain: false,
        typing: false,
    };
    let mut d = Decoder::default();
    d.push(input);
    while let Some(k) = d.take_distinct_lf(true) {
        if e.key(k, 20, 80) {
            return true;
        }
    }
    false
}
#[test]
fn review_replace() {
    let mut b = Buffer {
        data: b"cat cat cat".to_vec(),
        ..Default::default()
    };
    keys(&mut b, &Config::default(), b"\x1ccat\rdog\rYNA");
    assert_eq!(b.data, b"dog cat dog");
}

#[test]
fn review_undo() {
    let mut b = Buffer::default();
    keys(&mut b, &Config::default(), "helloé\x1bu".as_bytes());
    assert!(b.data.is_empty());
    b.undo(true);
    assert_eq!(b.data, "helloé".as_bytes());
}

#[test]
fn review_mixed() {
    let p = env::temp_dir().join(format!("mixed-{}", std::process::id()));
    let o = Config::default();
    fs::write(&p, b"a\nb\r\n").unwrap();
    let mut b = Buffer::open(p.clone(), &o).unwrap();
    b.insert(b"X");
    b.save(&p, &o).unwrap();
    let data = fs::read(&p).unwrap();
    fs::remove_file(p).unwrap();
    assert_eq!(data, b"Xa\nb\n");
}

#[test]
fn review_conflict() {
    let p = env::temp_dir().join(format!("changed-{}", std::process::id()));
    let o = Config::default();
    fs::write(&p, b"old\n").unwrap();
    let mut b = Buffer::open(p.clone(), &o).unwrap();
    fs::write(&p, b"new\n").unwrap();
    keys(&mut b, &o, b"X\x13");
    let data = fs::read(&p).unwrap();
    fs::remove_file(p).unwrap();
    assert_eq!(data, b"new\n");
}

#[test]
fn review_exit() {
    let p = env::temp_dir().join(format!("exit-{}", std::process::id()));
    let mut b = Buffer {
        path: p.clone(),
        ..Default::default()
    };
    let closed = keys(&mut b, &Config::default(), b"X\x18y");
    if p.exists() {
        fs::remove_file(p).unwrap()
    }
    assert!(!closed);
}

#[test]
fn review_position() {
    for (arg, pos) in [("+,3", 2), ("+/second", 6)] {
        let (_, v) = config(
            &["-I".into(), arg.into(), "suite/inputs/position".into()],
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!((v.len(), v[0].pos), (1, pos));
    }
}

#[test]
fn review_keys() {
    let mut b = Buffer {
        data: b"one two\nthree\n".to_vec(),
        ..Default::default()
    };
    keys(&mut b, &Config::default(), b"\x0a\x01\x1b[1;5CX\x11one\r");
    assert_eq!(b.data, b"one Xtwo three\n");
    assert_eq!(b.pos, 0);
}
