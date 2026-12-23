//! The file manager's operations on real folders: a name clash answered with Keep Both, Skip,
//! and Replace; an item not replaced by one inside it; a copy cancelled part way, which removes
//! its partial file and keeps the item it would have replaced; two items with one name
//! trashed and put back where they were; a failed copy that removes only what it made; a move
//! and a Move to Trash across file systems that remove only what they copied; a move across
//! file systems while another writer saves at the destination's name, and one whose copy
//! another writer changes; Put Back refused for an item inside a trashed folder; no drops
//! inside a trashed folder; a move through a link to the folder that holds the item; a folder
//! saved into after the user agreed to replace it; a replacement that cannot take the name,
//! which puts the old item back; a cancel while the folder to be replaced is checked again,
//! which keeps it; another program's item at the private name chosen for a replaced one, which
//! stays; and Back and Forward after a new visit.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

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

/// Gives `answer` to each clash (`later`, if given, to each after the first), cancels once `cancel_after` bytes have gone, and runs
/// `meanwhile` once, when a byte has been copied and `once` (if given) exists: what another
/// program does part way.
struct Script {
    answer: Answer,
    later: Option<Answer>,
    asked: Vec<String>,
    cancel_after: Option<u64>,
    bytes: u64,
    once: Option<PathBuf>,
    meanwhile: Option<Box<dyn FnOnce()>>,
}

impl Script {
    fn answering(answer: Answer) -> Self {
        Script { answer, later: None, asked: Vec::new(), cancel_after: None, bytes: 0, once: None, meanwhile: None }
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
        self.later.filter(|_| self.asked.len() > 1).unwrap_or(self.answer)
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
fn a_link_to_a_folder_is_that_folder_when_moving_through_it() {
    // `alias` links to `real`, so an item of one is already in the other, and replacing
    // alias/b with real/b/b would delete real/b/b first.
    use std::os::unix::fs::symlink;
    for cross in [false, true] {
        let s = Scratch::new(&format!("alias-{cross}"));
        let (real, alias, other) = (s.0.join("real"), s.0.join("alias"), s.0.join("other"));
        fs::create_dir_all(real.join("b/b")).unwrap();
        fs::create_dir_all(real.join("sub")).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(real.join("note"), b"the only copy").unwrap();
        fs::write(real.join("b/b/deep"), b"deep").unwrap();
        symlink(&real, &alias).unwrap();
        let run = |op: Op| {
            ops::force_cross_device(cross);
            let out = ops::run(&op, &mut Script::answering(Answer::Replace));
            ops::force_cross_device(false);
            out
        };
        for (from, into) in [(&real, &alias), (&alias, &real)] {
            let out = run(Op::Move { sources: vec![from.join("note")], into: into.clone() });
            assert_eq!(fs::read(real.join("note")).ok().as_deref(), Some(&b"the only copy"[..]), "cross {cross}: {out:?}");
            assert_eq!(out.done, [into.join("note")], "cross {cross}: {out:?}");
        }
        let out = run(Op::Move { sources: vec![real.join("b/b")], into: alias.clone() });
        assert_eq!(fs::read(real.join("b/b/deep")).ok().as_deref(), Some(&b"deep"[..]), "cross {cross}: {out:?}");
        assert_eq!(out.errors.len(), 1, "cross {cross}: {out:?}");
        let out = run(Op::Copy { sources: vec![real.clone()], into: alias.join("sub") });
        assert_eq!(out.errors.len(), 1, "cross {cross}: {out:?}");
        assert!(names(&real.join("sub")).is_empty(), "cross {cross}");

        // A link that is itself the item is only a link: replacing one that leads to the
        // source's folder leaves that folder, and moving one moves the link.
        symlink(&real, other.join("b")).unwrap();
        let out = run(Op::Move { sources: vec![real.join("b"), alias.clone()], into: other.clone() });
        assert!(out.errors.is_empty(), "cross {cross}: {out:?}");
        assert_eq!(fs::read(other.join("b/b/deep")).unwrap(), b"deep", "cross {cross}");
        assert_eq!(fs::read_link(other.join("alias")).unwrap(), real, "cross {cross}");
        assert_eq!(names(&real), ["note", "sub"], "cross {cross}");
        assert_eq!(names(&other), ["alias", "b"], "cross {cross}");
    }
}

#[test]
fn a_folder_saved_into_after_the_answer_is_asked_about_again() {
    // The user agrees to replace pack; while the new pack copies, another program saves a new
    // file into the old one, or changes one deep inside it. Replace no longer covers that.
    for saved in ["late", "sub/doc"] {
        let s = Scratch::new(&format!("late-{}", saved.len()));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(from.join("pack")).unwrap();
        fs::create_dir_all(into.join("pack/sub")).unwrap();
        fs::write(from.join("pack/big.bin"), vec![1u8; 1024 * 1024]).unwrap();
        fs::write(into.join("pack/sub/doc"), b"old").unwrap();
        let save = into.join("pack").join(saved);
        let mut c = Script {
            answer: Answer::Replace,
            later: Some(Answer::Skip),
            ..Script::meanwhile(move || fs::write(save, b"saved meanwhile").unwrap())
        };
        let out = ops::run(&Op::Copy { sources: vec![from.join("pack")], into: into.clone() }, &mut c);
        assert_eq!(fs::read(into.join("pack").join(saved)).ok().as_deref(), Some(&b"saved meanwhile"[..]), "{saved}: {out:?}");
        assert_eq!(c.asked, ["pack", "pack"], "{saved}");
        assert_eq!((out.skipped, names(&into)), (1, vec!["pack".to_string()]), "{saved}: {out:?}");
    }
}

#[test]
fn an_item_is_put_back_when_its_replacement_cannot_take_its_name() {
    // The rename that gives the replacement its name fails once the old item has left it. When
    // the share is gone for good the old item cannot get its name back either, but it is still
    // there, and the error says under what name.
    for (cross, gone_for_good) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("cross {cross}, gone for good {gone_for_good}");
        let s = Scratch::new(&format!("publish-{cross}-{gone_for_good}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(into.join("item")).unwrap();
        fs::write(from.join("item"), b"new").unwrap();
        fs::write(into.join("item/old"), b"old").unwrap();
        let (dst, mut failed) = (into.join("item"), false);
        ops::before_rename(Some(Box::new(move |_, to| {
            if (failed && gone_for_good) || (!failed && to == dst && dst.symlink_metadata().is_err()) {
                failed = true;
                return Err(std::io::Error::from_raw_os_error(5));
            }
            Ok(())
        })));
        ops::force_cross_device(cross);
        let out = ops::run(&Op::Move { sources: vec![from.join("item")], into: into.clone() }, &mut Script::answering(Answer::Replace));
        ops::force_cross_device(false);
        ops::before_rename(None);
        let left = names(&into);
        assert_eq!(left.len(), 1, "{case}: {left:?} {out:?}");
        assert_eq!(fs::read(into.join(&left[0]).join("old")).unwrap(), b"old", "{case}: {out:?}");
        assert_eq!(fs::read(from.join("item")).unwrap(), b"new", "{case}");
        if gone_for_good {
            assert!(out.errors.iter().any(|e| e.contains(&left[0])), "{case}: {out:?}");
        } else {
            assert_eq!((left[0].as_str(), out.errors.len()), ("item", 1), "{case}: {out:?}");
        }
    }
}

/// Agrees to replace, then cancels once `left` more cancellation checks have passed, counting
/// from when `armed` is set.
struct CancelAt {
    armed: Rc<Cell<bool>>,
    left: Cell<usize>,
}

impl Control for CancelAt {
    fn progress(&mut self, _: &Progress) {}
    fn ask(&mut self, _: &str, _: &Path) -> Answer {
        Answer::Replace
    }
    fn cancelled(&self) -> bool {
        if !self.armed.get() {
            return false;
        }
        let left = self.left.get();
        self.left.set(left.saturating_sub(1));
        left == 0
    }
}

#[test]
fn a_cancel_while_the_old_folder_is_checked_again_keeps_it() {
    // The user agreed to replace pack, and its replacement is ready but finds the name taken, so
    // the old pack is read again before it is moved aside. A cancel at any check from there on
    // keeps both folders whole; there is one for each of the old pack's four entries and one
    // after them.
    for (moving, cross) in [(false, false), (true, false), (true, true)] {
        let mut points = 0;
        loop {
            let case = format!("moving {moving}, cross {cross}, cancelled at check {points}");
            let s = Scratch::new(&format!("cancel-check-{moving}-{cross}-{points}"));
            let (from, into) = (s.0.join("from"), s.0.join("into"));
            fs::create_dir_all(from.join("pack")).unwrap();
            fs::create_dir_all(into.join("pack/sub")).unwrap();
            fs::write(from.join("pack/new"), b"new").unwrap();
            fs::write(into.join("pack/old"), b"old").unwrap();
            fs::write(into.join("pack/sub/doc"), b"doc").unwrap();
            let armed = Rc::new(Cell::new(false));
            let arm = armed.clone();
            ops::before_rename(Some(Box::new(move |_, _| {
                arm.set(true);
                Ok(())
            })));
            ops::force_cross_device(cross);
            let sources = vec![from.join("pack")];
            let op = if moving { Op::Move { sources, into: into.clone() } } else { Op::Copy { sources, into: into.clone() } };
            let out = ops::run(&op, &mut CancelAt { armed, left: Cell::new(points) });
            ops::force_cross_device(false);
            ops::before_rename(None);
            assert!(out.errors.is_empty(), "{case}: {out:?}");
            assert_eq!(names(&into), ["pack"], "{case}: {out:?}");
            if !out.cancelled {
                assert_eq!(names(&into.join("pack")), ["new"], "{case}: {out:?}");
                break;
            }
            assert_eq!(names(&into.join("pack")), ["old", "sub"], "{case}");
            assert_eq!(fs::read(into.join("pack/sub/doc")).unwrap(), b"doc", "{case}");
            assert_eq!(fs::read(from.join("pack/new")).unwrap(), b"new", "{case}");
            assert!(out.done.is_empty(), "{case}: {out:?}");
            points += 1;
        }
        assert!(points >= 5, "moving {moving}, cross {cross}: only {points} checks before the old folder is moved aside");
    }
}

#[test]
fn an_item_at_the_private_name_for_the_old_one_is_left_alone() {
    // Moving the old item aside finds another program's item at the private name chosen, or
    // fails for another reason with one there; or the share makes the rename and loses the
    // answer, after which it may give the item another inode number. The other program's item
    // keeps its name, and the old item is replaced or is back.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Aside {
        Taken,
        TakenAndFails,
        AnswerLost,
        AnswerLostAndRenumbered,
    }
    for aside in [Aside::Taken, Aside::TakenAndFails, Aside::AnswerLost, Aside::AnswerLostAndRenumbered] {
        let lost = matches!(aside, Aside::AnswerLost | Aside::AnswerLostAndRenumbered);
        let s = Scratch::new(&format!("aside-{aside:?}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("item"), b"new").unwrap();
        fs::write(into.join("item"), b"old").unwrap();
        let (dst, theirs) = (into.join("item"), Rc::new(RefCell::new(None)));
        let chosen = theirs.clone();
        ops::before_rename(Some(Box::new(move |old, new| {
            if old != dst || chosen.borrow().is_some() {
                return Ok(());
            }
            *chosen.borrow_mut() = Some(new.to_path_buf());
            match aside {
                Aside::AnswerLost => fs::rename(old, new)?,
                Aside::AnswerLostAndRenumbered => {
                    fs::write(new, fs::read(old)?)?;
                    fs::File::options().write(true).open(new)?.set_modified(old.metadata()?.modified()?)?;
                    fs::remove_file(old)?;
                }
                _ => fs::write(new, b"theirs")?,
            }
            if aside == Aside::Taken { Ok(()) } else { Err(std::io::Error::from_raw_os_error(5)) }
        })));
        let out = ops::run(&Op::Move { sources: vec![from.join("item")], into: into.clone() }, &mut Script::answering(Answer::Replace));
        ops::before_rename(None);
        let theirs = theirs.borrow().clone().unwrap();
        let want: &[u8] = if aside == Aside::Taken { b"new" } else { b"old" };
        assert_eq!(fs::read(into.join("item")).ok().as_deref(), Some(want), "{aside:?}: {out:?}");
        assert_eq!(from.join("item").exists(), aside != Aside::Taken, "{aside:?}: {out:?}");
        assert_eq!(out.errors.len(), usize::from(aside != Aside::Taken), "{aside:?}: {out:?}");
        if lost {
            assert_eq!(names(&into), ["item"], "{out:?}");
        } else {
            assert_eq!(fs::read(&theirs).ok().as_deref(), Some(&b"theirs"[..]), "{aside:?}: {out:?}");
            assert_eq!(names(&into).len(), 2, "{aside:?}: {out:?}");
        }
    }
}

#[test]
fn a_save_made_while_an_item_is_replaced_is_kept() {
    // Between the old folder leaving its name and the new one taking it, another program saves
    // into the old one through a folder it had open, or makes an item with the name. Neither
    // save is lost: what is left of the old folder is given a free name, and is reported.
    for takes_name in [false, true] {
        let s = Scratch::new(&format!("gap-{takes_name}"));
        let (from, into) = (s.0.join("from"), s.0.join("into"));
        fs::create_dir_all(from.join("pack")).unwrap();
        fs::create_dir_all(into.join("pack")).unwrap();
        fs::write(from.join("pack/new"), b"new").unwrap();
        fs::write(into.join("pack/old"), b"old").unwrap();
        let (dst, folder, mut done) = (into.join("pack"), into.clone(), false);
        ops::before_rename(Some(Box::new(move |_, to| {
            if !done && to == dst && dst.symlink_metadata().is_err() {
                done = true;
                if takes_name {
                    fs::write(&dst, b"theirs")?;
                } else {
                    fs::write(folder.join(&names(&folder)[0]).join("late"), b"late")?;
                }
            }
            Ok(())
        })));
        let mut c = Script { later: Some(Answer::Skip), ..Script::answering(Answer::Replace) };
        let out = ops::run(&Op::Move { sources: vec![from.join("pack")], into: into.clone() }, &mut c);
        ops::before_rename(None);
        assert_eq!(names(&into), ["pack", "pack 2"], "{out:?}");
        assert!(out.errors.len() == 1 && out.errors[0].contains("pack 2"), "{out:?}");
        if takes_name {
            assert_eq!(fs::read(into.join("pack")).unwrap(), b"theirs");
            assert_eq!(names(&into.join("pack 2")), ["old"]);
            assert_eq!((c.asked.len(), names(&from.join("pack"))), (2, vec!["new".to_string()]));
        } else {
            assert_eq!(names(&into.join("pack")), ["new"]);
            assert_eq!(fs::read(into.join("pack 2/late")).unwrap(), b"late");
        }
    }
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
