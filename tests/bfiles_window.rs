//! Files' window without a compositor: a drop goes into the folder that was under the pointer at
//! the release, however the rows have scrolled before or since; the pointer leaves no row highlighted; and
//! a resize draws again even when it gives the layout no new unit.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use breengel::folders::Reader;
use libbreenix::ui_clock;
use libbui::tree::{Flag, Node, Role};
use libbui::{InputState, Key, KeyInput};

#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/history.rs"]
mod history;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/open.rs"]
mod open;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/ops.rs"]
mod ops;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/pasteboard.rs"]
mod pasteboard;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/trash.rs"]
mod trash;
#[allow(dead_code)]
#[path = "../userspace/programs/src/bfiles/ui.rs"]
mod ui;

const SIZE: (i32, i32) = (700, 400);

/// A window on a folder of forty folders, removed when the test ends.
struct Files {
    home: PathBuf,
    app: ui::App,
    reader: Reader,
}

impl Files {
    fn open(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("bfiles-window-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        for i in 0..40 {
            fs::create_dir_all(home.join(format!("many/f{i:02}"))).unwrap();
        }
        fs::write(home.join("note"), b"kept").unwrap();
        let trash = trash::Trash::for_home(&home, None);
        let pasteboard = pasteboard::Pasteboard::new(Some(&home), 0);
        let app = ui::App::new(SIZE.0, SIZE.1, &home, &home.join("many"), Vec::new(), trash, pasteboard);
        let mut files = Files { home, app, reader: Reader::new() };
        files.until("the folder is listed", |f| f.rows().len() > 5);
        files
    }

    /// Run the window's loop until `done`.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done(self) {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(2));
            self.app.exchange(&mut self.reader);
        }
    }

    fn rows(&self) -> Vec<Node> {
        let row = |n: &Node| n.role == Role::Listitem && n.name.starts_with('f');
        self.app.tree_nodes().into_iter().filter(row).collect()
    }

    /// The row under the pointer, or the one a drop would go into.
    fn marked(&self) -> Option<String> {
        self.rows().into_iter().find(|n| n.flags.contains(&Flag::Hovered)).map(|n| n.name)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn a_drop_goes_into_the_folder_that_was_under_the_release() {
    let mut files = Files::open("drop");
    let note = files.home.join("note");
    let data = [note.to_str().unwrap().as_bytes(), b"\0"].concat();
    // The status bar is 30 high, and the rows scroll under a drag this near their end.
    let at = (SIZE.0 / 2, SIZE.1 - 30 - 8);
    files.app.drag_over(at, false, || Some(data));
    let aimed = files.marked().expect("a folder is under the pointer");
    let first = files.rows()[0].bounds;
    std::thread::sleep(Duration::from_millis(40));
    files.app.exchange(&mut files.reader);
    assert_eq!(files.rows()[0].bounds, first, "the rows wait before they move under a drag");
    // The release is here, but its drop comes only after another folder has slid under it.
    let released = ui_clock::now_ns();
    files.until("the rows scroll", |f| f.marked().is_some_and(|now| now != aimed));
    files.app.drag_drop(at, false, released);
    files.until("the move ends", |f| f.app.take_effects().iter().any(|e| matches!(e, ui::Effect::Finish)));
    assert!(files.home.join("many").join(&aimed).join("note").exists(), "it went elsewhere than {aimed}");
}

#[test]
fn a_drop_follows_rows_that_a_key_scrolled_under_a_still_pointer() {
    let mut files = Files::open("key");
    let data = [files.home.join("note").to_str().unwrap().as_bytes(), b"\0"].concat();
    // The middle of the window: only the key scrolls the rows here.
    let at = (SIZE.0 / 2, SIZE.1 / 2);
    files.app.drag_over(at, false, || Some(data));
    let before = files.marked().expect("a folder is under the pointer");
    files.app.key(&KeyInput::new(Key::End));
    files.app.exchange(&mut files.reader);
    let (x, y) = (i64::from(at.0), i64::from(at.1));
    let under = files.rows().into_iter().find(|n| {
        let [left, top, w, h] = n.bounds;
        (left..left + w).contains(&x) && (top..top + h).contains(&y)
    }).expect("a folder is under the pointer still").name;
    assert_ne!(under, before, "End scrolls the rows");
    assert_eq!(files.marked().as_ref(), Some(&under), "the outline follows");
    files.app.drag_drop(at, false, ui_clock::now_ns());
    files.until("the move ends", |f| f.app.take_effects().iter().any(|e| matches!(e, ui::Effect::Finish)));
    assert!(files.home.join("many").join(&under).join("note").exists(), "it went elsewhere than {under}");
}

#[test]
fn a_drawing_opens_in_gus_kit() {
    let entry = libbui::widget::file_browser::Entry::file(b"Cat.GUS", 9);
    assert_eq!(open::command("/home/Cat.GUS", &entry), Ok(vec!["/usr/bin/guskit".to_owned(), "/home/Cat.GUS".to_owned()]));
    assert_eq!(open::describe(&entry), "Gus Kit drawing");
}

#[test]
fn a_pointer_that_leaves_takes_the_highlight_with_it() {
    let mut files = Files::open("leave");
    files.app.pointer(&InputState::from_raw(SIZE.0 / 2, SIZE.1 / 2, 0, 0, 1));
    assert!(files.marked().is_some());
    files.app.pointer_leave(2);
    assert_eq!(files.marked(), None);
}

#[test]
fn a_resize_draws_again_when_the_layout_stays_the_same() {
    let mut files = Files::open("resize");
    files.app.take_redraw();
    // 799 and 800 device pixels are both 400 units at a scale of 2.
    files.app.resize(SIZE.0, SIZE.1);
    assert!(files.app.take_redraw());
}
