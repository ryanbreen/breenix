//! The Open and Save picker over the shared file browser: the name's ending, the question
//! before replacing, New Folder through the system, Open's kinds, and a click on Save. Geometry
//! and colours are the look's; these tests name neither.
use std::collections::BTreeMap;
use std::sync::Mutex;

use libbui::clipboard::{self, Clipboard};
use libbui::widget::file_browser::{Clock, Entry, FolderSource, Held, Place, PlaceIcon};
use libbui::widget::file_picker::{FileKind, FilePicker, PickerEvent, PickerSource};
use libbui::{InputState, Key, KeyInput, Rect, Theme};

/// A disk in memory that answers reads, and makes folders, at the next exchange.
#[derive(Default)]
struct Disk {
    folders: BTreeMap<Vec<u8>, Vec<Entry>>,
    asked: Vec<Vec<u8>>,
    making: Vec<Vec<u8>>,
    made: Vec<Vec<u8>>,
    /// The time now, five hours behind UTC, and the zone's number.
    now: Option<i64>,
    zone: u64,
}

impl FolderSource for Disk {
    fn request(&mut self, path: &[u8]) {
        self.asked.push(path.to_vec());
    }
    fn poll(&mut self) -> Option<(Vec<u8>, Result<Vec<Entry>, Vec<u8>>)> {
        let path = self.asked.pop()?;
        let listing = self.folders.get(&path).cloned().ok_or_else(|| b"No such file or directory".to_vec());
        Some((path, listing))
    }
    fn clock(&self) -> Option<Clock> {
        Some(Clock { now: self.now?, zone: self.zone, offset: |_| -5 * 3600, hours_24: false })
    }
}

impl PickerSource for Disk {
    fn make_folder(&mut self, path: &[u8]) {
        self.making.push(path.to_vec());
    }
    fn made(&mut self) -> Option<(Vec<u8>, Result<(), Vec<u8>>)> {
        let path = self.making.pop()?;
        let split = path.iter().rposition(|&b| b == b'/').unwrap_or(0);
        let parent = if split == 0 { b"/".to_vec() } else { path[..split].to_vec() };
        self.folders.entry(parent).or_default().push(Entry::folder(&path[split + 1..]));
        self.folders.insert(path.clone(), Vec::new());
        self.made.push(path.clone());
        Some((path, Ok(())))
    }
}

fn disk() -> Disk {
    let mut d = Disk::default();
    d.folders.insert(b"/home/gus".to_vec(), vec![
        Entry::file(b"notes.txt", 12),
        Entry::folder(b"pictures"),
        Entry::file(b"art.png", 4000),
    ]);
    d.folders.insert(b"/home/gus/pictures".to_vec(), vec![Entry::file(b"cat.png", 9)]);
    d
}

fn places() -> Vec<Place> {
    vec![Place::new(b"Home", b"/home/gus", PlaceIcon::Home), Place::new(b"Computer", b"/", PlaceIcon::Computer)]
}

const WINDOW: Rect = Rect::new(0, 0, 1000, 680);

fn save(name: &str) -> (FilePicker, Disk) {
    let kinds = vec![FileKind::new("PNG image", &["png"]), FileKind::new("BMP image", &["bmp"])];
    let mut p = FilePicker::save(WINDOW, "Save As", places(), b"/home/gus", b"/home/gus", kinds, name.as_bytes(), Theme::active());
    let mut d = disk();
    assert_eq!(p.exchange(&mut d), PickerEvent::None);
    (p, d)
}

fn key(k: Key) -> KeyInput<'static> {
    KeyInput::new(k)
}
fn cmd(text: &'static str) -> KeyInput<'static> {
    KeyInput::text(text).with_modifiers(false, false, false, true)
}
fn type_in(p: &mut FilePicker, s: &str) {
    for c in s.split_inclusive(|_| true) {
        assert_eq!(p.key(&KeyInput::text(c)), PickerEvent::None);
    }
}

#[test]
fn a_saved_name_keeps_or_takes_its_kind_s_ending_and_replaces_only_when_answered() {
    let (mut p, _) = save("art.png");
    // Typing replaces the selected stem and keeps the ending.
    type_in(&mut p, "sketch");
    assert_eq!(p.name(), "sketch.png");

    // A name without an ending takes the kind's; one with another offered kind's takes that kind.
    p.key(&cmd("a"));
    type_in(&mut p, "plain");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::Save(b"/home/gus/plain.png".to_vec()));
    let (mut p, _) = save("art.png");
    p.key(&cmd("a"));
    type_in(&mut p, "old.bmp");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::Save(b"/home/gus/old.bmp".to_vec()));
    assert_eq!(p.kind().map(|k| k.label.as_str()), Some("BMP image"));

    // An existing name asks; Escape answers Cancel, and the picker stays.
    let (mut p, _) = save("art.png");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::None);
    assert!(p.asking());
    assert_eq!(p.key(&key(Key::Escape)), PickerEvent::None);
    assert!(!p.asking());
    // Return answers the default, Keep Both.
    p.key(&key(Key::Enter));
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::KeepBoth(b"/home/gus/art.png".to_vec()));
    // Replace, reached by Tab and pressed with Space, saves over it.
    p.key(&key(Key::Enter));
    p.key(&key(Key::Tab));
    assert_eq!(p.key(&key(Key::Space)), PickerEvent::Replace(b"/home/gus/art.png".to_vec()));
}

#[test]
fn a_kind_takes_the_place_of_the_endings_it_replaces() {
    let kinds = || vec![FileKind::new("Drawing", &["gus"]).in_place_of(&["png"])];
    for (typed, saved) in [("fish.PNG", Some("fish.gus")), ("fish", Some("fish.gus")), ("fish.Gus", Some("fish.Gus")), ("fish.txt", None)] {
        let mut p = FilePicker::save(WINDOW, "Save As", places(), b"/home/gus", b"/home/gus", kinds(), b"", Theme::active());
        p.exchange(&mut disk());
        p.key(&cmd("a"));
        type_in(&mut p, typed);
        assert_eq!(p.key(&key(Key::Enter)), saved.map_or(PickerEvent::None, |name| PickerEvent::Save(format!("/home/gus/{name}").into_bytes())), "{typed}");
    }
}

/// The app is asked once for the picture of each file in view that can be opened, and of nothing else.
#[test]
fn each_file_in_view_wants_its_small_picture_once() {
    let kinds = vec![FileKind::new("Images", &["png", "gus"])];
    let mut p = FilePicker::open(WINDOW, places(), b"/home/gus", b"/home/gus", kinds.clone(), Theme::active());
    let mut d = disk();
    let home = d.folders.get_mut(&b"/home/gus"[..]).unwrap();
    home.extend([Entry::file(b"cat.gus", 9), Entry::file(b"old.bmp", 9)]);
    home.extend((0..100).map(|i| Entry::file(format!("sketch {i:02}.gus").as_bytes(), 9)));
    p.exchange(&mut d);
    assert!(p.browser().wanted_pictures().is_empty(), "nobody asked for pictures");
    let mut p = p.with_pictures();
    let wanted = p.browser().wanted_pictures();
    assert_eq!(wanted[..3], [&b"/home/gus/art.png"[..], b"/home/gus/cat.gus", b"/home/gus/sketch 00.gus"]);
    assert!(wanted.len() < 30, "only those in view: {}", wanted.len());
    for path in wanted {
        p.set_picture(path, None);
    }
    assert!(p.browser().wanted_pictures().is_empty());
}

/// A save waiting for its folder's listing is for that folder: leaving it drops the save, so the
/// listing that lands later does not save.
#[test]
fn a_save_waiting_for_its_folder_is_dropped_when_the_picker_leaves_it() {
    let (mut p, mut d) = save("art.png");
    d.folders.insert(b"/home/gus/shared".to_vec(), Vec::new());
    p.key(&cmd("a"));
    type_in(&mut p, "shared/new");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::None, "the save waits for the folder's listing");
    assert_eq!(p.folder(), b"/home/gus/shared");
    p.key(&KeyInput::new(Key::Up).with_modifiers(false, false, false, true));
    assert_eq!(p.folder(), b"/home/gus");
    for _ in 0..3 {
        assert_eq!(p.exchange(&mut d), PickerEvent::None, "the late listing saves nothing");
    }
}

#[test]
fn new_folder_refuses_a_taken_name_then_makes_it_through_the_system_and_goes_in() {
    let (mut p, mut d) = save("art.png");
    let new_folder = KeyInput::text("N").with_modifiers(true, false, false, true);
    p.key(&new_folder);
    assert!(p.asking());
    type_in(&mut p, "pictures");
    p.key(&key(Key::Enter));
    assert!(p.asking(), "a name already in the folder is refused in the question");
    for _ in 0.."pictures".len() {
        p.key(&key(Key::Backspace));
    }
    type_in(&mut p, "Comics");
    p.key(&key(Key::Enter));
    assert!(!p.asking());
    for _ in 0..3 {
        p.exchange(&mut d);
    }
    assert_eq!(d.made, vec![b"/home/gus/Comics".to_vec()]);
    assert_eq!(p.folder(), b"/home/gus/Comics");
    // The name stays, so Return now saves into the new folder.
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::Save(b"/home/gus/Comics/art.png".to_vec()));
}

#[test]
fn open_chooses_only_its_kinds_and_return_on_a_folder_goes_into_it() {
    let kinds = vec![FileKind::new("Images", &["png", "bmp"])];
    let mut p = FilePicker::open(WINDOW, places(), b"/home/gus", b"/home/gus", kinds, Theme::active());
    let mut d = disk();
    p.exchange(&mut d);
    let mut t = 0;
    let mut jump = |p: &mut FilePicker, s: &'static str| {
        t += 5_000;
        p.set_time(t);
        p.key(&KeyInput::text(s))
    };
    jump(&mut p, "n");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::None, "a text file is not an image");
    jump(&mut p, "p");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::None);
    p.exchange(&mut d);
    assert_eq!(p.folder(), b"/home/gus/pictures");
    jump(&mut p, "c");
    assert_eq!(p.key(&key(Key::Enter)), PickerEvent::Open(b"/home/gus/pictures/cat.png".to_vec()));
}

/// An app that opens the picker sets no clock: the source has it. The dates change when the local
/// day does (05:00 UTC here) and when the zone does, and the picker draws again then and not each
/// second. In December New York and Lima are both five hours behind UTC, but not in July, so a new
/// zone counts whatever its offset now.
#[test]
fn the_dates_follow_the_source_s_local_day() {
    let (mut p, mut d) = save("art.png");
    let mut redraws_at = |now: i64, zone: u64| {
        (d.now, d.zone) = (Some(now), zone);
        p.exchange(&mut d);
        p.take_redraw()
    };
    let midnight = 1_797_915_600;
    redraws_at(midnight - 3600, 0);
    assert!(!redraws_at(midnight - 1, 0));
    assert!(redraws_at(midnight, 0));
    assert!(!redraws_at(midnight + 1, 0));
    assert!(redraws_at(midnight + 2, 1), "another zone with the same offset now");
    assert!(!redraws_at(midnight + 3, 1));
}

/// The desktop's clipboard. Only one test in this file uses it.
struct Desktop(Mutex<String>);
impl Clipboard for Desktop {
    fn get(&self) -> Option<String> {
        Some(self.0.lock().unwrap().clone())
    }
    fn set(&self, text: &str) -> bool {
        *self.0.lock().unwrap() = text.into();
        true
    }
}
static DESKTOP: Desktop = Desktop(Mutex::new(String::new()));
static CONNECTION: &dyn Clipboard = &DESKTOP;

/// Each field a picker can show: the name, New Folder's question, and Go to.
#[test]
fn command_a_c_x_and_v_edit_every_field_in_the_picker() {
    clipboard::connect(&CONNECTION);
    let new_folder = KeyInput::text("N").with_modifiers(true, false, false, true);
    for (field, opens_it) in [("name", None), ("new folder", Some(new_folder)), ("go to", Some(cmd("k")))] {
        let (mut p, _) = save("art.png");
        let shown = |p: &FilePicker| (p.asking(), p.browser().going_to());
        if let Some(chord) = opens_it {
            p.key(&chord);
        }
        assert_eq!(shown(&p), (field == "new folder", field == "go to"), "{field}: the field is open");
        type_in(&mut p, "x");
        p.key(&cmd("a"));
        type_in(&mut p, "one");
        p.key(&cmd("a"));
        p.key(&cmd("x"));
        assert_eq!(*DESKTOP.0.lock().unwrap(), "one", "{field}: Command X takes the text Command A selected");
        p.key(&cmd("v"));
        p.key(&cmd("v"));
        p.key(&cmd("a"));
        p.key(&cmd("c"));
        assert_eq!(*DESKTOP.0.lock().unwrap(), "oneone", "{field}: Command V twice, then Command C");
        // The keys went to this field and to no other.
        assert_eq!(shown(&p), (field == "new folder", field == "go to"), "{field}: the field stays open");
        assert_eq!(p.name(), if field == "name" { "oneone" } else { "art.png" }, "{field}: the name");
    }
}

/// The old picker's Save button ignored a typed name (only Return took it): a click on Save,
/// with the keys in the name field or in the tree, saves the name typed.
#[test]
fn a_click_on_save_saves_the_typed_name() {
    let click = |p: &mut FilePicker, id: &str| {
        let nodes = p.tree_nodes("t", None, WINDOW);
        let b = nodes.iter().find(|n| n.key == format!("t/{id}")).expect("the button is shown").bounds;
        let (x, y) = ((b[0] + b[2] / 2) as i32, (b[1] + b[3] / 2) as i32);
        assert_eq!(p.pointer(&InputState::from_raw(x, y, 1, 0, 1_000), Held::default()), PickerEvent::None);
        p.pointer(&InputState::from_raw(x, y, 0, 1, 1_050), Held::default())
    };
    let (mut p, _) = save("art.png");
    type_in(&mut p, "fresh");
    assert_eq!(click(&mut p, "default"), PickerEvent::Save(b"/home/gus/fresh.png".to_vec()));
    let (mut p, _) = save("art.png");
    type_in(&mut p, "fresh");
    p.key(&key(Key::Tab));
    assert_eq!(click(&mut p, "default"), PickerEvent::Save(b"/home/gus/fresh.png".to_vec()));
    assert_eq!(click(&mut p, "cancel"), PickerEvent::Cancel);
}
