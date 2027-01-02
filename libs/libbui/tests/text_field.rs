//! The text field in the hands of a person: selecting with the mouse, the clipboard, undo, and
//! what a password field lets out.
use std::sync::Mutex;

use libbui::clipboard::{self, Clipboard};
use libbui::widget::dialog::{Dialog, Kind};
use libbui::widget::text_field::{TextEvent, TextField};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};

const RECT: Rect = Rect { x: 10, y: 10, w: 300, h: 24 };

/// The desktop's clipboard, one to a test's thread.
struct Desktop(Mutex<Vec<(std::thread::ThreadId, String)>>);
impl Clipboard for Desktop {
    fn get(&self) -> Option<String> {
        let me = std::thread::current().id();
        self.0.lock().unwrap().iter().rev().find(|(of, _)| *of == me).map(|(_, text)| text.clone())
    }
    fn set(&self, text: &str) -> bool {
        self.0.lock().unwrap().push((std::thread::current().id(), text.into()));
        true
    }
}
static DESKTOP: Desktop = Desktop(Mutex::new(Vec::new()));
static CONNECTION: &dyn Clipboard = &DESKTOP;

fn field(text: &str) -> TextField {
    clipboard::connect(&CONNECTION);
    let mut f = TextField::new(RECT, 100);
    f.insert_str(text);
    f.set_focused(true);
    f
}
fn cmd(letter: &str) -> KeyInput<'_> {
    KeyInput::text(letter).with_modifiers(false, false, false, true)
}
/// The pointer over the left half of the character at `at`, or past the end.
fn over(f: &TextField, at: usize) -> i32 {
    let mut probe = field(f.text());
    probe.select(at, at);
    probe.cursor_x() + 1
}

#[test]
fn the_mouse_selects_by_character_by_word_and_everything() {
    let mut f = field("open my-file.txt now");
    let at = |x, now, before, ms| InputState::from_raw(x, 20, now, before, ms);
    let (four, nine) = (over(&f, 5), over(&f, 9));
    // A drag, which may leave the field; the button coming up ends it.
    f.update(&at(four, 1, 0, 1000));
    f.update(&at(nine, 1, 1, 1010));
    assert_eq!(f.selected_text(), "my-f");
    f.update(&at(2000, 1, 1, 1020));
    assert_eq!(f.selected_text(), "my-file.txt now");
    f.update(&at(2000, 0, 1, 1030));
    f.update(&at(four, 0, 0, 1040));
    assert_eq!(f.selected_text(), "my-file.txt now");
    // One press clears it, a second selects a word and drags by words, a third everything.
    let press = |f: &mut TextField, ms| {
        f.update(&at(nine, 1, 0, ms));
        f.selected_text().to_string()
    };
    assert_eq!(press(&mut f, 5000), "");
    f.update(&at(nine, 0, 1, 5050));
    assert_eq!(press(&mut f, 5100), "file");
    f.update(&at(over(&f, 14), 1, 1, 5110));
    assert_eq!(f.selected_text(), "file.txt");
    f.update(&at(nine, 0, 1, 5150));
    assert_eq!(press(&mut f, 9000), "", "a drag was half of a double-click");
    for (ms, want) in [(9100, "file"), (9200, "open my-file.txt now"), (9900, "")] {
        f.update(&at(nine, 0, 1, ms - 50));
        assert_eq!(press(&mut f, ms), want);
    }
    // Typing between two quick presses parts them.
    f.update(&at(nine, 0, 1, 9950));
    f.key(&KeyInput::text("a"));
    assert_eq!(press(&mut f, 10000), "", "a word was typed between the two presses");
}

#[test]
fn cut_paste_and_undo_keep_to_one_line() {
    let mut f = field("one two");
    f.select(4, 7);
    assert_eq!(f.key(&cmd("x")), TextEvent::Changed);
    assert_eq!((f.text(), DESKTOP.get().as_deref()), ("one ", Some("two")));
    DESKTOP.set("two\r\nthree\tfour\n");
    assert_eq!(f.key(&cmd("v")), TextEvent::Changed);
    assert_eq!(f.text(), "one twothree four");
    // Each is one step back; typing after a selection is a step of its own.
    assert_eq!(f.key(&cmd("z")), TextEvent::Changed);
    assert_eq!(f.text(), "one ");
    f.key(&cmd("z"));
    assert_eq!((f.text(), f.selected_text()), ("one two", "two"));
    f.key(&KeyInput::text("2"));
    f.key(&cmd("a"));
    f.key(&KeyInput::text("3"));
    f.key(&cmd("z"));
    assert_eq!((f.text(), f.selected_text()), ("one 2", "one 2"));
    // An empty paste leaves the selection, and Return is the form's.
    DESKTOP.set("\n");
    assert_eq!(f.key(&cmd("v")), TextEvent::None);
    assert_eq!(f.key(&KeyInput::new(Key::Enter)), TextEvent::Submitted);
    assert_eq!(f.text(), "one 2");
}

#[test]
fn a_secret_is_never_in_the_tree_or_on_the_clipboard() {
    let secret = "Tr0ub4dor & 3";
    let mut f = field("").secret().name("Password");
    DESKTOP.set("before");
    for c in secret.split_inclusive(|_| true) {
        assert_eq!(f.key(&KeyInput::text(c)), TextEvent::Changed);
    }
    f.key(&cmd("a"));
    f.key(&cmd("c"));
    f.key(&cmd("x"));
    assert_eq!(DESKTOP.get().as_deref(), Some("before"));
    assert_eq!((f.text(), f.selected_text(), f.secret_bytes()), ("", "", Some(secret.as_bytes())));
    let nodes = f.tree_nodes("password", None, RECT, Theme::active());
    let shown = format!("{nodes:?}");
    assert!(!shown.contains("Tr0") && !shown.contains("dor"), "{shown}");
    assert_eq!(nodes[0].value, libjson::json!({"secret": true, "length": 13}));
    // It takes a paste, and undo keeps no copy.
    DESKTOP.set("new\n");
    f.key(&cmd("v"));
    f.key(&cmd("z"));
    assert_eq!(f.secret_bytes(), Some(&b"new"[..]));
    // It drops tabs, so a tab alone is an empty paste, and leaves the selection.
    f.key(&cmd("a"));
    DESKTOP.set("\t");
    assert_eq!(f.key(&cmd("v")), TextEvent::None);
    assert_eq!(f.secret_bytes(), Some(&b"new"[..]));
    // A double-click does not show where its words are.
    f.clear();
    assert!(f.is_empty());
}

#[test]
fn a_dialogs_field_takes_drags_and_the_clipboard() {
    clipboard::connect(&CONNECTION);
    let mut d = Dialog::new("Rename", "").field("Name", "sketch.png", 64).button(1, "Rename", Kind::Default)
        .open(Rect::new(0, 0, 640, 400), Theme::active());
    let r = d.focused_field_mut().unwrap().rect;
    let at = |x, now, before| InputState::from_raw(x, r.y + r.h / 2, now, before, 1000);
    d.update(&at(r.right() - 4, 1, 0));
    d.update(&at(r.x - 40, 1, 1));
    d.update(&at(r.x - 40, 0, 1));
    d.key(&cmd("c"));
    assert_eq!(DESKTOP.get().as_deref(), Some("sketch.png"));
    d.key(&KeyInput::new(Key::End));
    d.key(&cmd("v"));
    assert_eq!(d.text(0), "sketch.pngsketch.png");
}
