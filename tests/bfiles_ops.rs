//! The file manager's operations on real folders: a name clash answered with Keep Both, Skip,
//! and Replace; an item not replaced by one inside it; a copy cancelled part way, which removes
//! its partial file and keeps the item it would have replaced; two items with one name
//! trashed and put back where they were; a failed copy that removes only what it made; a move
//! and a Move to Trash across file systems that remove only what they copied; a move across
//! file systems while another writer saves at the destination's name, and one whose copy
//! another writer changes; Put Back refused for an item inside a trashed folder; no drops
//! inside a trashed folder; and Back and Forward after a new visit.

use std::fs;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/trash.rs"]
mod trash;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/ops.rs"]
mod ops;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/history.rs"]
mod history;

use ops::{Answer, Control, Op, Progress};

/// A folder of the test's own, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bfiles-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Gives `answer` to each clash, cancels once `cancel_after` bytes have gone, and runs
/// `meanwhile` once, when a byte has been copied and `once` (if given) exists: what another
/// program does part way.
struct Script {
    answer: Answer,
    asked: Vec<String>,
    cancel_after: Option<u64>,
    bytes: u64,
    once: Option<PathBuf>,
    meanwhile: Option<Box<dyn FnOnce()>>,
}

impl Script {
    fn answering(answer: Answer) -> Self {
        Script { answer, asked: Vec::new(), cancel_after: None, bytes: 0, once: None, meanwhile: None }
    }

    fn meanwhile(f: impl FnOnce() + 'static) -> Self {
        Script { meanwhile: Some(Box::new(f)), ..Script::answering(Answer::Stop) }
    }
}

impl Control for Script {
    fn progress(&mut self, p: &Progress) {
        self.bytes = p.bytes;
        if p.bytes > 0 && self.once.as_ref().map_or(true, |f| f.exists()) {
            if let Some(f) = self.meanwhile.take() {
                f();
            }
        }
    }
    fn ask(&mut self, name: &str, _folder: &Path) -> Answer {
        self.asked.push(name.to_string());
        self.answer
    }
    fn cancelled(&self) -> bool {
        self.cancel_after.is_some_and(|n| self.bytes >= n)
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn a_name_clash_is_asked_once_and_each_answer_does_what_it_says() {
    for (answer, want, kept) in [
        (Answer::KeepBoth, vec!["a.txt", "photo 2.png", "photo.png"], b"old".as_slice()),
        (Answer::Skip, vec!["a.txt", "photo.png"], b"old".as_slice()),
        (Answer::Replace, vec!["a.txt", "photo.png"], b"new".as_slice()),
    ] {
        let s = Scratch::new(&format!("clash-{answer:?}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("photo.png"), b"new").unwrap();
        fs::write(from.join("a.txt"), b"a").unwrap();
        fs::write(into.join("photo.png"), b"old").unwrap();
        let mut c = Script::answering(answer);
        let out = ops::run(&Op::Copy { sources: vec![from.join("a.txt"), from.join("photo.png")], into: into.clone() }, &mut c);
        assert_eq!(c.asked, ["photo.png"], "{answer:?}");
        assert_eq!(names(&into), want, "{answer:?}");
        assert_eq!(fs::read(into.join("photo.png")).unwrap(), kept, "{answer:?}");
        assert!(out.errors.is_empty() && !out.cancelled, "{answer:?}: {out:?}");
        assert_eq!(out.skipped, usize::from(answer == Answer::Skip), "{answer:?}");
        if answer == Answer::KeepBoth {
            assert_eq!(fs::read(into.join("photo 2.png")).unwrap(), b"new");
        }
        // A copy leaves its sources.
        assert_eq!(names(&from), ["a.txt", "photo.png"]);
    }
}

#[test]
fn a_copy_cancelled_part_way_leaves_no_partial_file() {
    // Into an empty folder, and over an item the user agreed to replace, which stays.
    for held in [false, true] {
        let s = Scratch::new(&format!("cancel-{held}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("big.bin"), vec![7u8; 2 * 1024 * 1024]).unwrap();
        if held {
            fs::write(into.join("big.bin"), b"old").unwrap();
        }
        let mut c = Script { cancel_after: Some(1), ..Script::answering(Answer::Replace) };
        let out = ops::run(&Op::Copy { sources: vec![from.join("big.bin")], into: into.clone() }, &mut c);
        assert!(out.cancelled, "{out:?}");
        assert!(c.bytes > 0 && c.bytes < 2 * 1024 * 1024, "the copy should stop part way, at {}", c.bytes);
        if held {
            assert_eq!(names(&into), ["big.bin"]);
            assert_eq!(fs::read(into.join("big.bin")).unwrap(), b"old");
        } else {
            assert!(names(&into).is_empty(), "left behind: {:?}", names(&into));
        }
        assert_eq!(fs::read(from.join("big.bin")).unwrap().len(), 2 * 1024 * 1024);
    }
}

#[test]
fn an_item_does_not_replace_the_folder_it_is_in() {
    // Replacing into/b with into/b/b would delete into/b/b first.
    let s = Scratch::new("inside");
    let inner = s.0.join("into/b/b");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("note.txt"), b"note").unwrap();
    let out = ops::run(&Op::Move { sources: vec![inner.clone()], into: s.0.join("into") }, &mut Script::answering(Answer::Replace));
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(fs::read(inner.join("note.txt")).unwrap(), b"note");
}

#[test]
fn two_items_with_one_name_go_to_the_trash_and_come_back_where_they_were() {
    let s = Scratch::new("trash");
    let home = s.0.join("home");
    let (docs, desk) = (home.join("Documents"), home.join("Desktop"));
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&desk).unwrap();
    fs::write(docs.join("notes.txt"), b"from documents").unwrap();
    fs::write(desk.join("notes.txt"), b"from desktop").unwrap();
    let bin = trash::Trash::for_home(&home, None);
    let sources = vec![docs.join("notes.txt"), desk.join("notes.txt")];
    let out = ops::run(&Op::Trash { sources, trash: bin.clone(), now: 1_766_400_000 }, &mut Script::answering(Answer::Stop));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(names(&bin.files), ["notes 2.txt", "notes.txt"]);
    assert_eq!(names(&bin.info), ["notes 2.txt.trashinfo", "notes.txt.trashinfo"]);
    assert!(!docs.join("notes.txt").exists() && !desk.join("notes.txt").exists());

    // Put both back, with the Documents folder itself gone meanwhile.
    fs::remove_dir_all(&docs).unwrap();
    let items = vec![bin.files.join("notes.txt"), bin.files.join("notes 2.txt")];
    let out = ops::run(&Op::PutBack { items, trash: bin.clone() }, &mut Script::answering(Answer::Stop));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(fs::read(docs.join("notes.txt")).unwrap(), b"from documents");
    assert_eq!(fs::read(desk.join("notes.txt")).unwrap(), b"from desktop");
    assert!(bin.is_empty() && names(&bin.info).is_empty(), "the Trash should be empty: {:?} {:?}", names(&bin.files), names(&bin.info));
}

#[test]
fn a_failed_copy_removes_only_what_it_made() {
    // While the copy is on pack/a.bin, another program saves its own pack/b.txt at the
    // destination and removes the source's b.txt: the copy fails there and removes what it
    // made, and the other program's folder stays.
    let s = Scratch::new("race");
    let (from, into) = (s.0.join("from"), s.0.join("into"));
    fs::create_dir_all(from.join("pack")).unwrap();
    fs::create_dir_all(&into).unwrap();
    fs::write(from.join("pack/a.bin"), vec![1u8; 1024 * 1024]).unwrap();
    fs::write(from.join("pack/b.txt"), b"ours").unwrap();
    let (theirs, gone) = (into.join("pack"), from.join("pack/b.txt"));
    let mut c = Script::meanwhile(move || {
        fs::create_dir_all(&theirs).unwrap();
        fs::write(theirs.join("b.txt"), b"theirs").unwrap();
        fs::remove_file(gone).unwrap();
    });
    let out = ops::run(&Op::Copy { sources: vec![from.join("pack")], into: into.clone() }, &mut c);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(names(&into), ["pack"]);
    assert_eq!(names(&into.join("pack")), ["b.txt"]);
    assert_eq!(fs::read(into.join("pack/b.txt")).unwrap(), b"theirs");
}

#[test]
fn a_move_across_file_systems_leaves_a_file_saved_meanwhile() {
    // A file saved into the source folder while a large sibling copies is not in the copy, so
    // it stays, with its folder; the copy holds a.bin and b.txt.
    ops::force_cross_device(true);
    let s = Scratch::new("xmove");
    let (from, into) = (s.0.join("from"), s.0.join("into"));
    fs::create_dir_all(from.join("pack")).unwrap();
    fs::create_dir_all(&into).unwrap();
    fs::write(from.join("pack/a.bin"), vec![1u8; 1024 * 1024]).unwrap();
    fs::write(from.join("pack/b.txt"), b"b").unwrap();
    let saved = from.join("pack/new.txt");
    let mut c = Script::meanwhile(move || fs::write(saved, b"saved meanwhile").unwrap());
    let out = ops::run(&Op::Move { sources: vec![from.join("pack")], into: into.clone() }, &mut c);
    ops::force_cross_device(false);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert!(out.errors[0].contains("1 item stayed"), "{out:?}");
    assert_eq!(names(&into.join("pack")), ["a.bin", "b.txt"]);
    assert_eq!(names(&from.join("pack")), ["new.txt"]);
    assert_eq!(fs::read(from.join("pack/new.txt")).unwrap(), b"saved meanwhile");
}

#[test]
fn a_move_across_file_systems_keeps_a_save_made_at_its_name_meanwhile() {
    // Another writer saves in place at the destination's name while the file copies. The save
    // stays whole, and the move asks: Keep Both puts the whole file beside it and removes the
    // original, and Stop and Skip keep the original and remove the copy.
    let ours = vec![b'x'; 1024 * 1024];
    for answer in [Answer::KeepBoth, Answer::Stop, Answer::Skip] {
        ops::force_cross_device(true);
        let s = Scratch::new(&format!("xsave-{answer:?}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("film.bin"), &ours).unwrap();
        let theirs = into.join("film.bin");
        let mut c = Script { answer, ..Script::meanwhile(move || fs::write(theirs, b"other save").unwrap()) };
        let out = ops::run(&Op::Move { sources: vec![from.join("film.bin")], into: into.clone() }, &mut c);
        ops::force_cross_device(false);
        assert!(fs::read(into.join("film.bin")).unwrap() == b"other save", "{answer:?}: the other save was changed: {out:?}");
        assert_eq!(c.asked, ["film.bin"], "{answer:?}");
        assert!(out.errors.is_empty(), "{answer:?}: {out:?}");
        if answer == Answer::KeepBoth {
            assert_eq!(names(&into), ["film 2.bin", "film.bin"]);
            assert!(fs::read(into.join("film 2.bin")).unwrap() == ours);
            assert!(names(&from).is_empty());
        } else {
            assert_eq!(names(&into), ["film.bin"], "{answer:?}");
            assert!(fs::read(from.join("film.bin")).unwrap() == ours, "{answer:?}");
        }
    }
}

#[test]
fn a_move_across_file_systems_keeps_the_original_when_another_writer_changes_its_copy() {
    // Another writer renames its own file over the finished copy of a.txt, or saves into it in
    // place, before the originals are removed. a.txt's original is now the only copy of its
    // bytes, so it stays and is reported; z.bin, whose copy is whole, moves.
    for in_place in [false, true] {
        ops::force_cross_device(true);
        let s = Scratch::new(&format!("xreplace-{in_place}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(from.join("pack")).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("pack/a.txt"), b"mine").unwrap();
        fs::write(from.join("pack/z.bin"), vec![1u8; 1024 * 1024]).unwrap();
        let (theirs, copy) = (s.0.join("theirs.txt"), into.join("pack/a.txt"));
        fs::write(&theirs, b"theirs").unwrap();
        let mut c = Script {
            once: Some(copy.clone()),
            ..Script::meanwhile(move || if in_place { fs::write(copy, b"theirs").unwrap() } else { fs::rename(theirs, copy).unwrap() })
        };
        let out = ops::run(&Op::Move { sources: vec![from.join("pack")], into: into.clone() }, &mut c);
        ops::force_cross_device(false);
        assert_eq!(out.errors.len(), 1, "in place {in_place}: {out:?}");
        assert!(out.errors[0].contains("stayed") && out.errors[0].contains("replaced"), "in place {in_place}: {out:?}");
        assert_eq!(fs::read(from.join("pack/a.txt")).unwrap(), b"mine", "in place {in_place}");
        assert_eq!(names(&from.join("pack")), ["a.txt"], "in place {in_place}");
        assert_eq!(fs::read(into.join("pack/a.txt")).unwrap(), b"theirs", "in place {in_place}");
        assert_eq!(fs::read(into.join("pack/z.bin")).unwrap().len(), 1024 * 1024, "in place {in_place}");
    }
}

#[test]
fn nothing_can_be_dropped_inside_a_trashed_folder() {
    // An item dropped into a trashed folder would keep its record at the top of the Trash and
    // go back inside that folder's original; the Trash itself still takes drops (Move to
    // Trash), and so does any folder outside it.
    let home = Path::new("/home/gus");
    let bin = trash::Trash::for_home(home, None);
    assert!(bin.takes_drops(&bin.files));
    assert!(bin.takes_drops(&home.join("Documents")));
    assert!(!bin.takes_drops(&bin.files.join("project")));
    assert!(!bin.takes_drops(&bin.files.join("project/notes")));
}

#[test]
fn moving_to_the_trash_across_file_systems_keeps_the_copy_when_the_original_stays_in_part() {
    // The original's "locked" folder refuses removal of its file (as a share that went away
    // part way would): the rest of the original is gone, so the Trash keeps the whole copy and
    // its record.
    use std::os::unix::fs::PermissionsExt;
    ops::force_cross_device(true);
    let s = Scratch::new("xtrash");
    let home = s.0.join("home");
    let pack = home.join("pack");
    fs::create_dir_all(pack.join("locked")).unwrap();
    fs::write(pack.join("a.bin"), vec![1u8; 1024 * 1024]).unwrap();
    fs::write(pack.join("locked/keep.txt"), b"keep").unwrap();
    fs::set_permissions(pack.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    let bin = trash::Trash::for_home(&home, None);
    let out = ops::run(&Op::Trash { sources: vec![pack.clone()], trash: bin.clone(), now: 1_766_400_000 }, &mut Script::answering(Answer::Stop));
    ops::force_cross_device(false);
    for locked in [pack.join("locked"), bin.files.join("pack/locked")] {
        let _ = fs::set_permissions(locked, fs::Permissions::from_mode(0o755));
    }
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(names(&bin.files.join("pack")), ["a.bin", "locked"]);
    assert_eq!(fs::read(bin.files.join("pack/locked/keep.txt")).unwrap(), b"keep");
    assert_eq!(bin.original(&bin.files.join("pack")).unwrap(), pack);
    assert_eq!(names(&pack), ["locked"]);
}

#[test]
fn put_back_refuses_an_item_inside_a_trashed_folder() {
    // report.txt and a folder holding its own report.txt, both trashed: the nested one has no
    // record, and must not take the top-level one's.
    let s = Scratch::new("nested");
    let home = s.0.join("home");
    let proj = home.join("proj");
    fs::create_dir_all(&proj).unwrap();
    fs::write(home.join("report.txt"), b"top").unwrap();
    fs::write(proj.join("report.txt"), b"nested").unwrap();
    let bin = trash::Trash::for_home(&home, None);
    let out = ops::run(&Op::Trash { sources: vec![home.join("report.txt"), proj.clone()], trash: bin.clone(), now: 1_766_400_000 }, &mut Script::answering(Answer::Stop));
    assert!(out.errors.is_empty(), "{out:?}");
    let nested = bin.files.join("proj/report.txt");
    let out = ops::run(&Op::PutBack { items: vec![nested.clone()], trash: bin.clone() }, &mut Script::answering(Answer::Stop));
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert!(nested.exists() && !home.join("report.txt").exists());
    let out = ops::run(&Op::PutBack { items: vec![bin.files.join("report.txt")], trash: bin.clone() }, &mut Script::answering(Answer::Stop));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(fs::read(home.join("report.txt")).unwrap(), b"top");
}

#[test]
fn a_new_visit_after_back_drops_the_forward_list() {
    let mut h = history::History::new(b"/home/gus");
    h.visit(b"/home/gus/Documents");
    h.visit(b"/home/gus/Documents/School");
    assert_eq!(h.back().as_deref(), Some(&b"/home/gus/Documents"[..]));
    assert!(h.can_forward());
    h.visit(b"/home/gus/Pictures");
    assert!(!h.can_forward());
    assert_eq!(h.back().as_deref(), Some(&b"/home/gus/Documents"[..]));
    assert_eq!(h.back().as_deref(), Some(&b"/home/gus"[..]));
    assert_eq!(h.back(), None);
    assert_eq!(h.forward().as_deref(), Some(&b"/home/gus/Documents"[..]));
}
