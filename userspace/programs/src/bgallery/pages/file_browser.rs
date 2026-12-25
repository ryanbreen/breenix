//! File browser: libbui::widget::file_browser, over sample folders that exist only here.
use libbui::tree::Node;
use libbui::widget::file_browser::{Answer, Choose, Clock, Entry, Event, FileBrowser, FolderSource, Held, Place, PlaceIcon};
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const HOME: &[u8] = b"/sample/home";
/// A fixed clock, so the Modified column reads the same from one picture to the next.
const NOW: i64 = 1_797_000_000;

/// The sample folders, answered at once; any other folder cannot be read.
#[derive(Default)]
struct Samples {
    asked: Vec<Vec<u8>>,
}

fn listing(folder: &[u8]) -> Result<Vec<Entry>, Vec<u8>> {
    let day = 86_400;
    Ok(match folder {
        b"/sample/home" => vec![
            Entry::folder(b"Sample folder A").modified(NOW - 2 * day),
            Entry::folder(b"Sample folder B").modified(NOW - 40 * day),
            Entry::folder(b".sample hidden folder").modified(NOW - day),
            Entry::file(b"Sample notes.txt", 1_204).modified(NOW - 3600),
            Entry::file(b"Sample picture.png", 48_310).modified(NOW - 5 * day),
            Entry { executable: true, ..Entry::file(b"Sample program", 912_400).modified(NOW - 90 * day) },
            Entry::file(b"Sample archive.tar", 3_400_000).modified(NOW - 400 * day),
        ],
        b"/sample/home/Sample folder A" => (1..=6).map(|i| Entry::file(format!("Sample file {i}.txt").as_bytes(), 100 * i).modified(NOW - i as i64 * day)).collect(),
        b"/sample/home/Sample folder B" => vec![Entry::file(b"Sample drawing.png", 20_480).modified(NOW - 7 * day)],
        b"/" => vec![Entry::folder(b"sample")],
        b"/sample" => vec![Entry::folder(b"home")],
        _ => return Err(b"Sample error: this folder cannot be read".to_vec()),
    })
}

impl FolderSource for Samples {
    fn request(&mut self, path: &[u8]) {
        self.asked.push(path.to_vec());
    }
    fn poll(&mut self) -> Option<Answer> {
        let folder = self.asked.pop()?;
        let answer = listing(&folder);
        Some((folder, answer))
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

fn places() -> Vec<Place> {
    vec![Place::new(b"Home", HOME, PlaceIcon::Home), Place::new(b"Computer", b"/", PlaceIcon::Computer)]
}

fn browser(r: Rect, start: &[u8], choose: Choose, theme: &Theme) -> FileBrowser {
    let mut b = FileBrowser::new(r, places(), HOME, start, choose, theme);
    b.set_clock(Clock { now: NOW, zone: 0, offset: |_| 0, hours_24: false });
    b.exchange(&mut Samples::default());
    b
}

fn names(paths: &[Vec<u8>]) -> String {
    let names: Vec<String> = paths
        .iter()
        .map(|p| String::from_utf8_lossy(p.rsplit(|b| *b == b'/').next().unwrap_or(p)).into_owned())
        .collect();
    names.join(", ")
}

pub struct Page {
    states: Vec<(&'static str, FileBrowser)>,
    live: FileBrowser,
    source: Samples,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let mut live = browser(Rect::new(0, 0, 560, 280), HOME, Choose::Many, Theme::active());
        live.set_focused(false);
        Self { states: Vec::new(), live, source: Samples::default(), report: String::new() }
    }
    /// Serve the live copy's folder reads and say what it reported.
    fn after(&mut self, event: Event) -> bool {
        let read = self.live.exchange(&mut self.source);
        // A Go to that waited for a folder reports once the folder is read.
        let went = self.live.take_event();
        let said = match if went == Event::None { event } else { went } {
            Event::None | Event::Unhandled => None,
            Event::Navigated(p) => Some(format!("Showing {}", String::from_utf8_lossy(&p))),
            Event::SelectionChanged => {
                let chosen = self.live.selection();
                Some(if chosen.is_empty() { "Nothing selected".into() } else { format!("Selected {}", names(&chosen)) })
            }
            Event::Open(paths) => Some(format!("Opened {}", names(&paths))),
            Event::Action(a, paths) => Some(format!("{a:?} on {}", names(&paths))),
            Event::ContextMenu { paths, .. } => Some(format!("Right-click on {}", names(&paths))),
            Event::Renamed { from, to } => Some(format!("Rename {} to {}", names(&[from]), names(&[to]))),
            Event::Cancel => Some("Cancelled".into()),
        };
        let reported = said.is_some();
        if let Some(said) = said {
            self.report = said;
        }
        self.live.take_redraw() || read || reported
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "File browser"
    }
    fn about(&self) -> &'static str {
        "Places, a path bar, and a folder tree with columns: what the file picker and file manager share."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let (w, h) = (l.inner_width(), 200);
        let home = |p: &str| [HOME, p.as_bytes()].concat();
        l.states();
        let mut normal = browser(l.cell("Normal, without the keyboard", w, h), HOME, Choose::One, t);
        normal.set_focused(false);
        let mut selected = browser(l.cell("Focused, a file selected", w, h), HOME, Choose::One, t);
        selected.select_only(&home("/Sample picture.png"));
        let mut expanded = browser(l.cell("A folder expanded", w, h), HOME, Choose::One, t);
        expanded.select_only(&home("/Sample folder A"));
        expanded.key(&KeyInput::new(Key::Right));
        expanded.exchange(&mut Samples::default());
        let mut several = browser(l.cell("Several selected", w, h), HOME, Choose::Many, t);
        several.key(&KeyInput::text("a").with_modifiers(false, false, false, true));
        let mut hidden = browser(l.cell("Hidden files shown, files dimmed by a filter", w, h), HOME, Choose::One, t);
        hidden.set_show_hidden(true);
        hidden.set_filter(Some(Box::new(|e: &Entry| e.is_dir || e.name.ends_with(b".png"))));
        let mut loading = FileBrowser::new(l.cell("Loading", w, h), places(), HOME, HOME, Choose::One, t);
        loading.exchange(&mut Never);
        let error = browser(l.cell("A folder that cannot be read", w, h), b"/sample/missing", Choose::One, t);
        let mut go_to = browser(l.cell("Go to (Command K)", w, h), HOME, Choose::One, t);
        go_to.open_go_to();
        for c in "~/Sample f".chars() {
            let mut s = [0; 4];
            go_to.key(&KeyInput::text(c.encode_utf8(&mut s)));
        }
        go_to.key(&KeyInput::new(Key::Tab));
        go_to.exchange(&mut Samples::default());
        let mut rename = browser(l.cell("Renaming in place", w, h), HOME, Choose::One, t);
        rename.begin_rename(&home("/Sample notes.txt"));
        let small = browser(l.cell("Very small", 260, 140), HOME, Choose::One, t);
        self.states = vec![
            ("Normal, without the keyboard", normal),
            ("Focused, a file selected", selected),
            ("A folder expanded", expanded),
            ("Several selected", several),
            ("Hidden files shown, files dimmed by a filter", hidden),
            ("Loading", loading),
            ("A folder that cannot be read", error),
            ("Go to (Command K)", go_to),
            ("Renaming in place", rename),
            ("Very small", small),
        ];
        let area = l.try_it(300);
        self.live.set_rect(Rect::new(area.x, area.y, area.w, 300), t);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.live.set_focused(stop == Some(0));
        stop.map(|_| self.live.rect())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let inside = self.live.rect().contains(input.mouse_x, input.mouse_y);
        self.live.set_time(input.time_ms);
        let event = self.live.pointer(input, Held::default());
        let redraw = self.after(event);
        Reply { redraw, pressed: (input.mouse_pressed && inside).then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let event = self.live.key(key);
        self.after(event)
    }
    fn takes_tab(&self) -> bool {
        // Tab completes in the Go to field.
        self.live.going_to()
    }
    fn secondary(&mut self, x: i32, y: i32) -> Reply {
        if !self.live.rect().contains(x, y) {
            return Reply::default();
        }
        let event = self.live.secondary(x, y);
        Reply { redraw: self.after(event), pressed: Some(0) }
    }
    fn set_time(&mut self, time_ms: u64) {
        self.live.set_time(time_ms);
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        if !self.live.rect().contains(x, y) {
            return false;
        }
        let event = self.live.wheel(steps);
        self.after(event);
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}
