use super::*;
use std::io::{Read, Seek, Write};

fn file(bytes: &[u8]) -> File {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("hexedit-{}-{n}", std::process::id()));
    let mut file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(path).unwrap();
    file.write_all(bytes).unwrap();
    file
}
fn contents(mut file: &File) -> Vec<u8> {
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    bytes
}
fn find(ed: &mut Editor, needle: &[u8], reverse: bool) -> bool {
    let mut search = ed.search(needle.to_vec(), reverse);
    loop {
        match ed.find(&mut search).unwrap() {
            Progress::Found => return true,
            Progress::Missing => return false,
            Progress::Unfinished => (),
        }
    }
}

#[test]
fn save_overwrites_only_changed_bytes() {
    let f = file(b"a\xffbc");
    let mut editor = Editor::new(f.try_clone().unwrap()).unwrap();
    assert!(find(&mut editor, b"\xffb", false));
    assert!(editor.put(0x55).unwrap());
    // An edit made elsewhere survives, because only the change is written.
    (&f).rewind().unwrap();
    (&f).write_all(b"Z").unwrap();
    editor.save().unwrap();
    assert_eq!(contents(&f), b"ZUbc");
    assert!(!editor.modified());
}

#[test]
fn extend_at_eof() {
    for initial in [b"ab".as_slice(), b""] {
        let f = file(initial);
        let mut e = Editor::new(f.try_clone().unwrap()).unwrap();
        for &b in b"XYZ" {
            e.put(b).unwrap();
            e.seek(e.pos + 1);
        }
        assert_eq!(e.bytes(0, 9).unwrap(), b"XYZ");
        assert!(!find(&mut e, b"X", false));
        e.undo();
        assert_eq!((e.size(), e.pos), (Some(2), 2));
        e.put(b'!').unwrap();
        e.save().unwrap();
        assert_eq!(contents(&f), b"XY!");
    }
}

#[test]
fn preserve_external_append() {
    let f = file(b"abc");
    let mut editor = Editor::new(f.try_clone().unwrap()).unwrap();
    editor.put(b'X').unwrap();
    (&f).write_all(b"more").unwrap();
    editor.save().unwrap();
    assert_eq!(contents(&f), b"Xbcmore");
}

#[test]
fn edits_and_searches_past_four_gibibytes() {
    let f = file(b"needle");
    let far = 5 << 30;
    f.set_len(far + 100).unwrap();
    let mut editor = Editor::new(f.try_clone().unwrap()).unwrap();
    // The match crosses two steps of the search, and half of it is unsaved.
    let at = far - 3;
    editor.seek(at);
    for &b in b"needle" {
        editor.put(b).unwrap();
        editor.seek(editor.pos + 1);
    }
    editor.seek(at - editor::STEP as u64 - 1);
    assert!(find(&mut editor, b"needle", false));
    assert_eq!(editor.pos, at);
    editor.seek(far + 100);
    assert!(find(&mut editor, b"needle", true));
    assert_eq!(editor.pos, at);
    let lines = lines(&mut editor, far - 16, 2, 16).unwrap();
    assert!(lines[0].starts_with(b"13FFFFFF0   00 00"), "{lines:?}");
    assert!(lines[1].ends_with(b" dle............."), "{lines:?}");
    editor.save().unwrap();
    let mut saved = [0; 8];
    std::os::unix::fs::FileExt::read_exact_at(&f, &mut saved, at - 1).unwrap();
    assert_eq!(&saved, b"\0needle\0");
}

#[test]
fn a_device_has_no_size_and_does_not_grow() {
    let mut zero = Editor::new(File::open("/dev/zero").unwrap()).unwrap();
    assert_eq!(zero.size(), None);
    zero.seek(6 << 30);
    assert_eq!(zero.bytes(zero.pos, 3).unwrap(), [0; 3]);
    let mut null = Editor::new(File::open("/dev/null").unwrap()).unwrap();
    assert_eq!(null.size(), Some(0));
    assert!(!null.put(1).unwrap());
}

#[test]
fn a_shortened_file_keeps_the_edits() {
    let f = file(&[b'a'; 200_000]);
    let mut editor = Editor::new(f.try_clone().unwrap()).unwrap();
    editor.put(b'X').unwrap();
    f.set_len(100).unwrap();
    assert!(editor.bytes(150_000, 1).is_err());
    assert_eq!(editor.bytes(0, 2).unwrap(), b"Xa");
    assert!(editor.save().is_err());
    assert!(editor.modified());
}
