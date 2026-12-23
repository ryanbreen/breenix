//! The shared file browser's keyboard behaviour: tree movement, Go to completion, and
//! choosing several items. Geometry and colours are the look's; these tests name neither.
use std::collections::BTreeMap;

use libbui::widget::file_browser::{Choose, Entry, Event, FileBrowser, FolderSource, Held, Place, PlaceIcon};
use libbui::{InputState, Key, KeyInput, Rect, Theme};

/// A disk in memory that answers the reads asked for at the next polls.
#[derive(Default)]
struct Disk {
    folders: BTreeMap<Vec<u8>, Result<Vec<Entry>, Vec<u8>>>,
    asked: Vec<Vec<u8>>,
    /// Reads asked for stay unanswered while this is set, as on a slow share.
    held: bool,
}

impl Disk {
    fn with(mut self, path: &str, entries: Vec<Entry>) -> Self {
        self.folders.insert(path.as_bytes().to_vec(), Ok(entries));
        self
    }
}

impl FolderSource for Disk {
    fn request(&mut self, path: &[u8]) {
        self.asked.push(path.to_vec());
    }
    fn poll(&mut self) -> Option<(Vec<u8>, Result<Vec<Entry>, Vec<u8>>)> {
        if self.held {
            return None;
        }
        let path = self.asked.pop()?;
        let listing = self.folders.get(&path).cloned().unwrap_or_else(|| Err(b"No such file or directory".to_vec()));
        Some((path, listing))
    }
}

fn disk() -> Disk {
    Disk::default()
        .with("/home/gus", vec![
            Entry::file(b"notes.txt", 12),
            Entry::folder(b"pictures"),
            Entry::file(b".profile", 3),
            Entry::folder(b"Documents"),
            Entry::folder(b"Downloads"),
            Entry::file(b"art.png", 4000),
        ])
        .with("/home/gus/pictures", vec![Entry::file(b"cat.png", 9), Entry::file(b"dog.png", 9)])
        .with("/home/gus/Documents", vec![])
}

fn key(k: Key) -> KeyInput<'static> {
    KeyInput::new(k)
}
fn cmd(text: &'static str) -> KeyInput<'static> {
    KeyInput::text(text).with_modifiers(false, false, false, true)
}

fn browser(choose: Choose) -> (FileBrowser, Disk) {
    let places = vec![Place::new(b"Home", b"/home/gus", PlaceIcon::Home), Place::new(b"Computer", b"/", PlaceIcon::Computer)];
    let mut b = FileBrowser::new(Rect::new(0, 0, 900, 560), places, b"/home/gus", b"", choose, Theme::active());
    let mut d = disk();
    b.exchange(&mut d);
    (b, d)
}

fn selected(b: &FileBrowser) -> Vec<String> {
    b.selection().iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect()
}

#[test]
fn arrows_walk_the_tree_open_and_close_folders_and_reach_parents() {
    let (mut b, mut d) = browser(Choose::One);
    // Folders first without regard to case; hidden files hidden.
    b.key(&key(Key::Down));
    assert_eq!(selected(&b), ["/home/gus/Documents"]);
    b.key(&key(Key::Down));
    b.key(&key(Key::Down));
    assert_eq!(selected(&b), ["/home/gus/pictures"]);
    // Right opens the folder (read off the drawing thread), Right again enters it.
    b.key(&key(Key::Right));
    assert!(b.loading(), "an opened folder loads until its listing lands");
    assert!(b.exchange(&mut d));
    b.key(&key(Key::Right));
    assert_eq!(selected(&b), ["/home/gus/pictures/cat.png"]);
    // Left from a child goes to its folder, a second Left closes it, and Down then skips the
    // closed rows.
    b.key(&key(Key::Left));
    assert_eq!(selected(&b), ["/home/gus/pictures"]);
    b.key(&key(Key::Left));
    b.key(&key(Key::Down));
    assert_eq!(selected(&b), ["/home/gus/art.png"]);
    // Typing a name jumps to it; Return reports a file, and opens a folder in place.
    b.key(&KeyInput::text("n"));
    assert_eq!(selected(&b), ["/home/gus/notes.txt"]);
    assert_eq!(b.key(&key(Key::Enter)), Event::Open(vec![b"/home/gus/notes.txt".to_vec()]));
    b.set_time(2_000);
    b.key(&KeyInput::text("d"));
    assert_eq!(b.key(&key(Key::Enter)), Event::Navigated(b"/home/gus/Documents".to_vec()));
    // Command Up goes back out with the folder selected; Command Shift period shows dot files.
    b.exchange(&mut d);
    b.key(&key(Key::Up).with_modifiers(false, false, false, true));
    b.exchange(&mut d);
    assert_eq!(selected(&b), ["/home/gus/Documents"]);
    b.key(&cmd(">").with_modifiers(true, false, false, true));
    b.key(&key(Key::End));
    b.set_time(4_000);
    b.key(&KeyInput::text("."));
    assert_eq!(selected(&b), ["/home/gus/.profile"]);
}

#[test]
fn go_to_completes_with_tab_lists_choices_and_keeps_a_wrong_path() {
    let (mut b, mut d) = browser(Choose::One);
    let typed = |b: &mut FileBrowser, s: &str| {
        for c in s.split_inclusive(|_| true) {
            b.key(&KeyInput::text(c));
        }
    };
    b.key(&cmd("k"));
    assert!(b.going_to());
    // ~ is home, and Tab completes the one match with its slash.
    typed(&mut b, "~/pic");
    b.key(&key(Key::Tab));
    let tree = b_nodes(&b);
    assert!(tree.contains(&"textfield ~/pictures/".to_string()), "{tree:?}");
    // A relative path: two matches complete as far as they agree, a second Tab lists them.
    for _ in 0.."~/pictures/".len() {
        b.key(&key(Key::Backspace));
    }
    typed(&mut b, "do");
    b.key(&key(Key::Tab));
    b.key(&key(Key::Tab));
    let tree = b_nodes(&b);
    assert!(tree.contains(&"listitem Documents/".to_string()) && tree.contains(&"listitem Downloads/".to_string()), "{tree:?}");
    // A wrong path says so and keeps the text.
    b.key(&key(Key::Escape));
    typed(&mut b, "x");
    b.key(&key(Key::Enter));
    b.exchange(&mut d);
    assert!(b.going_to());
    let tree = b_nodes(&b);
    assert!(tree.iter().any(|n| n.starts_with("status There is no folder or file at /home/gus/dox")), "{tree:?}");
    // A file's path opens its folder and selects it.
    for _ in 0..3 {
        b.key(&key(Key::Backspace));
    }
    typed(&mut b, "pictures/dog.png");
    assert_eq!(b.key(&key(Key::Enter)), Event::None, "the folder is read first");
    b.exchange(&mut d);
    assert!(!b.going_to());
    // The shell hears of it once, as if the folder had been read already.
    assert_eq!([b.take_event(), b.take_event()], [Event::Navigated(b"/home/gus/pictures".to_vec()), Event::None]);
    assert_eq!(b.folder(), b"/home/gus/pictures");
    assert_eq!(selected(&b), ["/home/gus/pictures/dog.png"]);
}

#[test]
fn shift_extends_and_command_a_selects_all_when_choosing_several() {
    let (mut b, _) = browser(Choose::Many);
    b.key(&key(Key::Down));
    b.key(&key(Key::Down).with_modifiers(true, false, false, false));
    b.key(&key(Key::Down).with_modifiers(true, false, false, false));
    assert_eq!(selected(&b), ["/home/gus/Documents", "/home/gus/Downloads", "/home/gus/pictures"]);
    b.key(&cmd("a"));
    assert_eq!(selected(&b).len(), 5, "every shown entry, hidden ones excluded");
    assert!(matches!(b.key(&cmd("c")), Event::Action(_, paths) if paths.len() == 5));
    // One-item browsers ignore Shift.
    let (mut one, _) = browser(Choose::One);
    one.key(&key(Key::Down));
    one.key(&key(Key::Down).with_modifiers(true, false, false, false));
    assert_eq!(selected(&one), ["/home/gus/Downloads"]);
}

fn type_in(b: &mut FileBrowser, s: &str) {
    for c in s.split_inclusive(|_| true) {
        b.key(&KeyInput::text(c));
    }
}

#[test]
fn a_late_listing_does_not_act_on_go_to_text_edited_since_return() {
    let places = vec![Place::new(b"Home", b"/home/gus", PlaceIcon::Home)];
    let mut d = Disk::default()
        .with("/home/gus", vec![Entry::folder(b"work")])
        .with("/home/gus/work", vec![Entry::file(b"report", 1), Entry::file(b"report1", 1), Entry::file(b"report2", 1)]);
    let mut b = FileBrowser::new(Rect::new(0, 0, 900, 560), places, b"/home/gus", b"", Choose::One, Theme::active());
    b.exchange(&mut d);
    b.key(&cmd("k"));
    type_in(&mut b, "~/work/report1");
    d.held = true;
    assert_eq!(b.key(&key(Key::Enter)), Event::None, "the folder is read first");
    b.exchange(&mut d);
    // The text changes before the listing lands: the old Return is dropped, not run on it.
    b.key(&key(Key::Backspace));
    d.held = false;
    b.exchange(&mut d);
    assert!(b.going_to(), "the field stays open for the text being typed");
    type_in(&mut b, "2");
    b.key(&key(Key::Enter));
    assert!(!b.going_to());
    assert_eq!(selected(&b), ["/home/gus/work/report2"]);
}

#[test]
fn a_tab_that_extends_an_ambiguous_name_is_the_first_of_two() {
    let (mut b, _) = browser(Choose::One);
    b.key(&cmd("k"));
    type_in(&mut b, "d");
    b.key(&key(Key::Tab));
    b.key(&key(Key::Tab));
    let tree = b_nodes(&b);
    assert!(tree.contains(&"textfield Do".to_string()), "{tree:?}");
    assert!(tree.contains(&"listitem Documents/".to_string()) && tree.contains(&"listitem Downloads/".to_string()), "{tree:?}");
}

#[test]
fn a_refresh_counts_as_loading_until_its_listing_lands() {
    let (mut b, mut d) = browser(Choose::One);
    assert!(!b.loading());
    d.held = true;
    b.refresh();
    b.exchange(&mut d);
    assert!(b.loading(), "the shell must keep waking for the new listing");
    d.held = false;
    b.exchange(&mut d);
    assert!(!b.loading());
}

#[test]
fn a_path_part_left_after_clipping_opens_its_own_folder() {
    use libbui::widget::Widget;
    let places = vec![Place::new(b"Computer", b"/", PlaceIcon::Computer)];
    let rect = Rect::new(0, 0, 360, 560);
    let mut b = FileBrowser::new(rect, places, b"/home/gus", b"/home/gus/pictures", Choose::One, Theme::active());
    b.exchange(&mut disk());
    let parts: Vec<_> = b.tree_nodes("browser", None, rect, Theme::active()).into_iter().filter(|n| n.key.starts_with("browser/path/")).collect();
    assert!(parts.len() >= 2 && parts[0].key != "browser/path/0", "the bar must clip its leading parts: {parts:?}");
    let [x, y, w, h] = parts[0].bounds;
    let click = InputState { mouse_x: (x + w / 2) as i32, mouse_y: (y + h / 2) as i32, time_ms: 0, mouse_down: true, mouse_pressed: true, mouse_released: false };
    let folder = parts[0].value.as_str().unwrap().as_bytes().to_vec();
    assert_eq!(b.pointer(&click, Held::default()), Event::Navigated(folder));
}

#[test]
fn inside_the_trash_the_path_bar_starts_at_the_trash_place() {
    use libbui::widget::Widget;
    let trash = "/home/gus/.local/share/Trash/files";
    let places = vec![
        Place::new(b"Home", b"/home/gus", PlaceIcon::Home),
        Place::new(b"Trash", b"/home/gus/.local/share/Trash/files/", PlaceIcon::Trash),
    ];
    let rect = Rect::new(0, 0, 900, 560);
    let start = format!("{trash}/Old");
    let mut b = FileBrowser::new(rect, places, b"/home/gus", start.as_bytes(), Choose::One, Theme::active());
    let mut d = disk().with(&start, vec![]);
    b.exchange(&mut d);
    let parts = |b: &FileBrowser| -> Vec<(String, String)> {
        b.tree_nodes("browser", None, rect, Theme::active())
            .into_iter()
            .filter(|n| n.key.starts_with("browser/path/"))
            .map(|n| (n.name, n.value.as_str().unwrap_or("").to_string()))
            .collect()
    };
    assert_eq!(parts(&b), [("Trash".to_string(), trash.to_string()), ("Old".to_string(), start.clone())]);
    // Outside it, the bar starts at Computer again.
    b.show(b"/home/gus");
    b.exchange(&mut d);
    let names: Vec<String> = parts(&b).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["Computer", "home", "gus"]);
}

#[test]
fn a_first_click_released_off_its_row_does_not_open_the_file_with_the_next() {
    use libbui::widget::Widget;
    let (mut b, _) = browser(Choose::One);
    let nodes = b.tree_nodes("browser", None, Rect::new(0, 0, 900, 560), Theme::active());
    let [x, y, w, h] = nodes.iter().find(|n| n.name == "notes.txt").expect("a row").bounds.map(|v| v as i32);
    let mut at = |dy: i32, now: u32, before: u32, ms: u64| {
        b.pointer(&InputState::from_raw(x + w / 2, y + h / 2 + dy, now, before, ms), Held::default())
    };
    at(0, 1, 0, 1000);
    at(-2 * h, 0, 1, 1050);
    assert_eq!(at(0, 1, 0, 1150), Event::None, "the only whole click opened the file");
    at(0, 0, 1, 1200);
    assert_eq!(at(0, 1, 0, 1300), Event::Open(vec![b"/home/gus/notes.txt".to_vec()]));
}

/// The semantic tree as "role name" lines.
fn b_nodes(b: &FileBrowser) -> Vec<String> {
    use libbui::widget::Widget;
    let clip = Rect::new(0, 0, 900, 560);
    b.tree_nodes("browser", None, clip, Theme::active())
        .iter()
        .map(|n| {
            let role = format!("{:?}", n.role).to_lowercase();
            let name = if n.role == libbui::tree::Role::Textfield { n.value.as_str().unwrap_or("").to_string() } else { n.name.clone() };
            format!("{role} {name}")
        })
        .collect()
}

/// In a narrow picker the sidebar was a quarter of the width, and cut "Home" to "H..." (DEV-678 (6)).
#[test]
fn places_have_room_for_their_whole_names_or_only_their_icons() {
    use libbui::widget::Widget;
    let theme = Theme::active();
    let side = |b: &FileBrowser| b.tree_nodes("b", None, Rect::new(0, 0, 900, 560), theme).iter().find(|n| n.key == "b/places").unwrap().bounds[2] as i32;
    let icons = 16 + 4 * theme.space.m;
    let (mut b, _) = browser(Choose::One);
    let whole = |name: &str| icons + libbui::text::text_width_at(name.as_bytes(), theme.text.body, theme) + theme.space.s;
    for w in [900, 520, 440, 360, 300, 240, 160] {
        b.set_rect(Rect::new(0, 0, w, 560), theme);
        let named = side(&b);
        assert!(named == icons || named >= whole("Computer"), "{named} of {w}");
        assert!(w < 360 || named != icons, "the names fit in {w}");
    }
    // A place that comes later, such as a share, is measured too.
    b.set_rect(Rect::new(0, 0, 440, 560), theme);
    let mut places = b.places().to_vec();
    places.push(Place::new(b"Holiday photos", b"/net/photos", PlaceIcon::Shared));
    b.set_places(places);
    assert!(side(&b) == icons || side(&b) >= whole("Holiday photos"), "{}", side(&b));
}

/// Files calls `forget_click` when a press becomes a drag: dropping an item back where it was
/// and clicking it did open it (review of #4457).
#[test]
fn a_press_that_became_a_drag_is_not_half_of_a_double_click() {
    use libbui::widget::Widget;
    for (dragged, want) in [(false, Event::Open(vec![b"/home/gus/art.png".to_vec()])), (true, Event::None)] {
        let (mut b, _) = browser(Choose::Many);
        let nodes = b.tree_nodes("b", None, Rect::new(0, 0, 900, 560), Theme::active());
        let row = nodes.iter().find(|n| n.name == "art.png").expect("the file is listed").bounds;
        let (x, y) = ((row[0] + row[2] / 2) as i32, (row[1] + row[3] / 2) as i32);
        b.pointer(&InputState::from_raw(x, y, 1, 0, 1000), Held::default());
        if dragged {
            b.forget_click();
        }
        b.pointer(&InputState::from_raw(x, y, 0, 1, 1100), Held::default());
        assert_eq!(b.pointer(&InputState::from_raw(x, y, 1, 0, 1200), Held::default()), want, "dragged: {dragged}");
    }
}
