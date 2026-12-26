//! File picker: libbui::widget::file_picker, Open and Save over the shared file browser, over
//! sample folders that exist only here. Each state is drawn as it appears over a window: the
//! window dimmed, the picker's panel in the middle.
use libbui::tree::Node;
use libbui::widget::file_browser::{Answer, Clock, Entry, FolderSource, Held, Place, PlaceIcon};
use libbui::widget::file_picker::{FileKind, FilePicker, PickerEvent, PickerSource};
use libbui::widget::Widget;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const HOME: &[u8] = b"/sample/home";
/// A fixed clock, so the Modified column reads the same from one picture to the next.
const NOW: i64 = 1_797_000_000;

/// The sample folders, answered at once, and any folders made here; any other folder cannot
/// be read.
#[derive(Default)]
struct Samples {
    asked: Vec<Vec<u8>>,
    making: Vec<Vec<u8>>,
    made: Vec<Vec<u8>>,
}

impl Samples {
    fn listing(&self, folder: &[u8]) -> Result<Vec<Entry>, Vec<u8>> {
        let day = 86_400;
        let mut entries = match folder {
            b"/sample/home" => vec![
                Entry::folder(b"Sample folder A").modified(NOW - 2 * day),
                Entry::folder(b"Sample folder B").modified(NOW - 40 * day),
                Entry::file(b"Sample notes.txt", 1_204).modified(NOW - 3600),
                Entry::file(b"Sample picture.png", 48_310).modified(NOW - 5 * day),
                Entry::file(b"Sample sketch.bmp", 192_054).modified(NOW - 9 * day),
                Entry::file(b"Sample archive.tar", 3_400_000).modified(NOW - 400 * day),
            ],
            b"/sample/home/Sample folder A" => (1..=6).map(|i| Entry::file(format!("Sample drawing {i}.png").as_bytes(), 9_000 * i).modified(NOW - i as i64 * day)).collect(),
            b"/sample/home/Sample folder B" => vec![Entry::file(b"Sample letter.txt", 2_048).modified(NOW - 7 * day)],
            b"/" => vec![Entry::folder(b"sample")],
            b"/sample" => vec![Entry::folder(b"home")],
            _ if self.made.iter().any(|m| m == folder) => Vec::new(),
            _ => return Err(b"Sample error: this folder cannot be read".to_vec()),
        };
        for m in &self.made {
            let split = m.iter().rposition(|&b| b == b'/').unwrap_or(0);
            if &m[..split] == folder {
                entries.push(Entry::folder(&m[split + 1..]).modified(NOW));
            }
        }
        Ok(entries)
    }
}

impl FolderSource for Samples {
    fn request(&mut self, path: &[u8]) {
        self.asked.push(path.to_vec());
    }
    fn poll(&mut self) -> Option<Answer> {
        let folder = self.asked.pop()?;
        let answer = self.listing(&folder);
        Some((folder, answer))
    }
}

impl PickerSource for Samples {
    fn make_folder(&mut self, path: &[u8]) {
        self.making.push(path.to_vec());
    }
    fn made(&mut self) -> Option<(Vec<u8>, Result<(), Vec<u8>>)> {
        let path = self.making.pop()?;
        self.made.push(path.clone());
        Some((path, Ok(())))
    }
}

/// A source that does not answer, so its folders stay loading.
struct Never;
impl FolderSource for Never {
    fn request(&mut self, _: &[u8]) {}
    fn poll(&mut self) -> Option<Answer> {
        None
    }
}
impl PickerSource for Never {
    fn make_folder(&mut self, _: &[u8]) {}
    fn made(&mut self) -> Option<(Vec<u8>, Result<(), Vec<u8>>)> {
        None
    }
}

fn places() -> Vec<Place> {
    vec![Place::new(b"Home", HOME, PlaceIcon::Home), Place::new(b"Computer", b"/", PlaceIcon::Computer)]
}

fn images() -> Vec<FileKind> {
    vec![FileKind::new("Images", &["png", "bmp"])]
}

fn image_kinds() -> Vec<FileKind> {
    vec![FileKind::new("PNG image", &["png"]), FileKind::new("BMP image", &["bmp"])]
}

fn settle(p: &mut FilePicker) {
    let mut s = Samples::default();
    for _ in 0..3 {
        p.exchange(&mut s);
    }
}

fn open(r: Rect, start: &[u8], theme: &Theme) -> FilePicker {
    let mut p = FilePicker::open(r, places(), HOME, start, images(), theme);
    p.set_clock(Clock { now: NOW, zone: 0, offset: |_| 0, hours_24: false });
    settle(&mut p);
    p
}

fn save(r: Rect, name: &str, theme: &Theme) -> FilePicker {
    let mut p = FilePicker::save(r, "Save As", places(), HOME, HOME, image_kinds(), name.as_bytes(), theme);
    p.set_clock(Clock { now: NOW, zone: 0, offset: |_| 0, hours_24: false });
    settle(&mut p);
    p
}

fn type_in(p: &mut FilePicker, s: &str) {
    for c in s.chars() {
        let mut b = [0; 4];
        p.key(&KeyInput::text(c.encode_utf8(&mut b)));
    }
}

fn cmd(letter: &'static str, shift: bool) -> KeyInput<'static> {
    KeyInput::text(letter).with_modifiers(shift, false, false, true)
}

/// Press and release the button the picker reports as `id`.
fn click(p: &mut FilePicker, id: &str) {
    let key = "p";
    let found = p.tree_nodes(key, None, Rect::new(-10_000, -10_000, 20_000, 20_000)).into_iter().find(|n| n.key == format!("{key}/{id}"));
    if let Some(n) = found {
        let (x, y) = ((n.bounds[0] + n.bounds[2] / 2) as i32, (n.bounds[1] + n.bounds[3] / 2) as i32);
        p.pointer(&InputState::from_raw(x, y, 1, 0, 0), Held::default());
        p.pointer(&InputState::from_raw(x, y, 0, 1, 10), Held::default());
    }
}

fn last_part(path: &[u8]) -> String {
    String::from_utf8_lossy(path.rsplit(|b| *b == b'/').next().unwrap_or(path)).into_owned()
}

pub struct Page {
    states: Vec<(&'static str, FilePicker)>,
    live: Option<FilePicker>,
    source: Samples,
    report: String,
    /// The live copy was just pressed, so it is in view under the pointer already.
    pressed: bool,
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: None, source: Samples::default(), report: String::new(), pressed: false }
    }
    /// Serve the live copy's folder reads and new folders, and say what it reported.
    fn after(&mut self, event: PickerEvent) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        let served = p.exchange(&mut self.source);
        let mut said = |e: PickerEvent| match e {
            PickerEvent::None => false,
            PickerEvent::Open(path) => {
                self.report = format!("Open \u{201c}{}\u{201d}", last_part(&path));
                true
            }
            PickerEvent::Save(path) => {
                self.report = format!("Save as {}", String::from_utf8_lossy(&path));
                true
            }
            PickerEvent::Replace(path) => {
                self.report = format!("Replace {}", String::from_utf8_lossy(&path));
                true
            }
            PickerEvent::KeepBoth(path) => {
                self.report = format!("Save beside {}", String::from_utf8_lossy(&path));
                true
            }
            PickerEvent::Cancel => {
                self.report = "Cancelled".into();
                true
            }
        };
        let reported = said(event) | said(served);
        p.take_redraw() || reported
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "File picker"
    }
    fn about(&self) -> &'static str {
        "Open and Save over the file browser: the name, the kind, New Folder, and a question before replacing."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let (w, h) = (l.inner_width(), 400);
        l.states();
        let mut opening = open(l.cell("Open, a picture chosen and other kinds dimmed", w, h), HOME, t);
        type_in(&mut opening, "Sample p");
        let saving = save(l.cell("Save, the name selected without its ending", w, h), "Sample drawing.png", t);
        let mut kinds = save(l.cell("Save, the kind list open", w, h), "Sample drawing.png", t);
        click(&mut kinds, "kind");
        let mut replace = save(l.cell("Save over a file: the question first", w, h), "Sample picture.png", t);
        replace.key(&KeyInput::new(Key::Enter));
        let mut folder = save(l.cell("New Folder (Command Shift N)", w, h), "Sample drawing.png", t);
        folder.key(&cmd("N", true));
        type_in(&mut folder, "Sample folder C");
        let mut refused = save(l.cell("A name of another kind, refused", w, h), "Sample drawing.png", t);
        refused.key(&cmd("a", false));
        type_in(&mut refused, "notes.txt");
        refused.key(&KeyInput::new(Key::Enter));
        // Go to (Command K) is the file browser's, shown on its page.
        let half = (w - page::GAP) / 2;
        let mut loading = FilePicker::open(l.cell("Loading", half, h), places(), HOME, HOME, images(), t);
        loading.exchange(&mut Never);
        let error = open(l.cell("A folder that cannot be read", half, h), b"/sample/missing", t);
        let small = save(l.cell("Very small", 420, 300), "Sample drawing.png", t);
        self.states = vec![
            ("Open, a picture chosen and other kinds dimmed", opening),
            ("Save, the name selected without its ending", saving),
            ("Save, the kind list open", kinds),
            ("Save over a file: the question first", replace),
            ("New Folder (Command Shift N)", folder),
            ("A name of another kind, refused", refused),
            ("Loading", loading),
            ("A folder that cannot be read", error),
            ("Very small", small),
        ];
        // The live copy moves with the page, keeping its folder, name, and selection.
        let area = l.try_it(h);
        let r = Rect::new(area.x, area.y, area.w, h);
        match &mut self.live {
            Some(live) => live.set_window(r, t),
            None => self.live = Some(save(r, "Sample drawing.png", t)),
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, p) in &self.states {
            p.draw(fb, theme);
        }
        if let Some(p) = &self.live {
            p.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        // Scrolling the panel into view on the press that focused it would move the button
        // under the pointer before its release.
        if core::mem::take(&mut self.pressed) {
            return None;
        }
        stop.and_then(|_| self.live.as_ref().map(Widget::rect))
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let Some(p) = self.live.as_mut() else { return Reply::default() };
        let inside = Widget::rect(p).contains(input.mouse_x, input.mouse_y);
        p.set_time(input.time_ms);
        let event = p.pointer(input, Held::default());
        let redraw = self.after(event);
        self.pressed = input.mouse_pressed && inside;
        Reply { redraw, pressed: self.pressed.then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        let event = p.key(key);
        self.after(event)
    }
    fn takes_tab(&self) -> bool {
        // Tab completes in the Go to field; otherwise it leaves the picker for the next control.
        self.live.as_ref().is_some_and(|p| p.browser().going_to())
    }
    fn set_time(&mut self, time_ms: u64) {
        if let Some(p) = self.live.as_mut() {
            p.set_time(time_ms);
        }
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        if !Widget::rect(p).contains(x, y) {
            return false;
        }
        let event = p.wheel(steps);
        self.after(event);
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, p)| (*c, p)), parent, clip, theme);
        if let Some(p) = &self.live {
            out.extend(page::nodes_of([("Try it", p)], parent, clip, theme));
        }
        out
    }
}
