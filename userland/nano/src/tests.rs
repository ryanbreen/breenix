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
        status: Vec::new(),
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
            "0.0.0",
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

#[test]
fn replace_all_wraps_once_from_the_cursor() {
    let text = b"a cat\nb cat\nc cat\n";
    for pos in [0, 6, text.len()] {
        let mut b = Buffer {
            data: text.to_vec(),
            pos,
            ..Default::default()
        };
        keys(&mut b, &Config::default(), b"\x1ccat\rdog\rA");
        assert_eq!(b.data, b"a dog\nb dog\nc dog\n", "cursor at {pos}");
    }
    // A replacement that contains the pattern ends at the starting match.
    let mut b = Buffer {
        data: b"cat x cat".to_vec(),
        pos: 4,
        ..Default::default()
    };
    keys(&mut b, &Config::default(), b"\x1ccat\rcatcat\rA");
    assert_eq!(b.data, b"catcat x catcat");
}

#[test]
fn replace_all_replaces_a_match_that_spans_the_cursor_once() {
    // The match under the cursor begins before it, so the sweep reaches it
    // only after the wrap, and the "A" must answer it rather than be typed.
    for (text, pos, want) in [
        (&b"cat cat"[..], 1, &b"dog dog"[..]),
        (b"cat", 1, b"dog"),
        (b"cat", 2, b"dog"),
    ] {
        let mut b = Buffer {
            data: text.to_vec(),
            pos,
            ..Default::default()
        };
        keys(&mut b, &Config::default(), b"\x1ccat\rdog\rA");
        let shown = text.escape_ascii();
        assert_eq!(b.data, want, "{shown} with the cursor at {pos}");
    }
}

#[test]
fn replace_all_skips_a_wrapped_match_that_reaches_past_the_start() {
    // From offset 1, "ab" is replaced by "b", giving "ab". After the wrap,
    // that "ab" starts before the first replaced match but ends in it.
    let mut b = Buffer {
        data: b"aab".to_vec(),
        pos: 1,
        ..Default::default()
    };
    keys(&mut b, &Config::default(), b"\x1cab\rb\rA");
    assert_eq!(b.data, b"ab");
}

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("nano-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("copies")).unwrap();
        fs::create_dir(dir.join("work")).unwrap();
        fs::write(dir.join("work/doc"), b"old\n").unwrap();
        Self(dir)
    }
    fn lock(&self) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(self.0.join("work"), fs::Permissions::from_mode(0o555)).unwrap();
    }
    fn copies(&self) -> usize {
        fs::read_dir(self.0.join("copies")).unwrap().count()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(self.0.join("work"), fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).unwrap().ino()
}

#[test]
fn save_writes_in_place_when_the_directory_refuses_a_temporary_file() {
    let s = Scratch::new("locked");
    let doc = s.0.join("work/doc");
    let before = inode(&doc);
    s.lock();
    let o = Config::default();
    let mut b = Buffer::open(doc.clone(), &o).unwrap();
    b.insert(b"new ");
    let method = b
        .save_by(&doc, &o, bu_sys::user_ids().1, &s.0.join("copies"))
        .unwrap();
    assert!(
        matches!(method, Saved::InPlace),
        "the test needs a non-root account"
    );
    assert_eq!(fs::read(&doc).unwrap(), b"new old\n");
    assert_eq!(inode(&doc), before);
    assert_eq!(s.copies(), 0);
    assert!(!b.dirty());
}

#[test]
fn save_writes_in_place_over_a_file_owned_by_another_user() {
    use std::os::unix::fs::MetadataExt;
    let s = Scratch::new("owner");
    let doc = s.0.join("work/doc");
    let before = inode(&doc);
    let owner = fs::metadata(&doc).unwrap().uid();
    let o = Config::default();
    let mut b = Buffer::open(doc.clone(), &o).unwrap();
    b.replace(0..b.data.len(), b"x");
    // The account saving is not the file's owner, so a rename would hand the
    // file to the account or fail to restore its owner.
    let method = b
        .save_by(&doc, &o, owner.wrapping_add(1).max(1), &s.0.join("copies"))
        .unwrap();
    assert!(matches!(method, Saved::InPlace));
    assert_eq!(fs::read(&doc).unwrap(), b"x\n");
    assert_eq!(inode(&doc), before);
    assert_eq!(s.copies(), 0);
}

#[test]
fn in_place_save_keeps_the_original_when_no_copy_can_be_made() {
    let s = Scratch::new("nocopy");
    let doc = s.0.join("work/doc");
    s.lock();
    let o = Config::default();
    let mut b = Buffer::open(doc.clone(), &o).unwrap();
    b.insert(b"new ");
    let missing = s.0.join("absent");
    assert!(b.save_by(&doc, &o, bu_sys::user_ids().1, &missing).is_err());
    assert_eq!(fs::read(&doc).unwrap(), b"old\n");
    assert!(b.dirty());
}

/// Open `doc` and save "new old\n" over it in place, as an account that does
/// not own it, with `overwrite` standing in for the in-place write.
fn save_in_place_with(
    s: &Scratch,
    overwrite: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
) -> (Buffer, io::Result<Saved>) {
    use std::os::unix::fs::MetadataExt;
    let doc = s.0.join("work/doc");
    let owner = fs::metadata(&doc).unwrap().uid();
    let o = Config::default();
    let mut b = Buffer::open(doc.clone(), &o).unwrap();
    b.insert(b"new ");
    let euid = owner.wrapping_add(1).max(1);
    let result = b.save_with(&doc, &o, euid, &s.0.join("copies"), overwrite);
    (b, result)
}
fn only_copy(s: &Scratch) -> PathBuf {
    let copies = fs::read_dir(s.0.join("copies"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(copies.len(), 1, "{copies:?}");
    copies[0].clone()
}

#[test]
fn a_full_disk_during_an_in_place_write_keeps_and_names_the_copy() {
    let s = Scratch::new("enospc");
    let (b, result) = save_in_place_with(&s, |out, bytes| {
        out.write_all(&bytes[..3])?;
        Err(io::ErrorKind::StorageFull.into())
    });
    let e = result.err().expect("the injected failure must surface");
    let copy = only_copy(&s);
    assert_eq!(fs::read(&copy).unwrap(), b"new old\n");
    // The target was overwritten part way, so the copy is the only full text.
    assert_eq!(fs::read(s.0.join("work/doc")).unwrap(), b"new\n");
    let status = save_failure(&e);
    assert!(
        status.ends_with(copy.as_os_str().as_bytes()),
        "{}",
        String::from_utf8_lossy(&status)
    );
    assert!(b.dirty());
}

#[test]
fn an_interrupted_in_place_write_keeps_the_copy() {
    let s = Scratch::new("interrupted");
    // A write that stops part way without returning, as when the process dies.
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        save_in_place_with(&s, |out, bytes| {
            out.write_all(&bytes[..3]).unwrap();
            panic!("interrupted")
        })
    }));
    assert!(died.is_err());
    assert_eq!(fs::read(only_copy(&s)).unwrap(), b"new old\n");
    // A failed sync, which can report an interruption, keeps it too.
    let s = Scratch::new("sync");
    let (_, result) = save_in_place_with(&s, |out, bytes| {
        out.write_all(bytes)?;
        Err(io::ErrorKind::Interrupted.into())
    });
    let e = result.err().expect("the injected failure must surface");
    let copy = only_copy(&s);
    assert_eq!(fs::read(&copy).unwrap(), b"new old\n");
    assert!(save_failure(&e).ends_with(copy.as_os_str().as_bytes()));
}

#[test]
fn a_failed_reopen_after_the_copy_is_synced_keeps_and_names_it() {
    let s = Scratch::new("reopen");
    // The target is gone by the time it is opened for the in-place write.
    let gone = s.0.join("work/gone");
    let result = buffer::write_in_place(&gone, b"new old\n", &s.0.join("copies"), |_, _| {
        panic!("nothing may be written without an open target")
    });
    let e = result.expect_err("the failed open must surface");
    assert_eq!(e.kind(), io::ErrorKind::NotFound);
    let copy = only_copy(&s);
    assert_eq!(fs::read(&copy).unwrap(), b"new old\n");
    assert!(save_failure(&e).ends_with(copy.as_os_str().as_bytes()));
}

#[test]
fn the_copy_goes_only_after_the_in_place_write_is_synced() {
    let s = Scratch::new("synced");
    let copies = s.0.join("copies");
    let (b, result) = save_in_place_with(&s, |out, bytes| {
        buffer::overwrite(out, bytes)?;
        // The write is complete and synced, and the copy is still there.
        let left = fs::read_dir(&copies).unwrap().count();
        assert_eq!(left, 1);
        Ok(())
    });
    assert!(matches!(result, Ok(Saved::InPlace)));
    assert_eq!(fs::read(s.0.join("work/doc")).unwrap(), b"new old\n");
    assert_eq!(s.copies(), 0);
    assert!(!b.dirty());
}

#[test]
fn save_keeps_hard_links_together() {
    let s = Scratch::new("links");
    let doc = s.0.join("work/doc");
    let other = s.0.join("work/other");
    fs::hard_link(&doc, &other).unwrap();
    let o = Config::default();
    let mut b = Buffer::open(doc.clone(), &o).unwrap();
    b.insert(b"new ");
    let method = b
        .save_by(&doc, &o, bu_sys::user_ids().1, &s.0.join("copies"))
        .unwrap();
    assert!(matches!(method, Saved::InPlace));
    assert_eq!(fs::read(&other).unwrap(), b"new old\n");
    assert_eq!(s.copies(), 0);
}
