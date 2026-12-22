//! File picker: libbui::widget::file_picker, over sample folders that exist only here.
use libbui::tree::Node;
use libbui::widget::file_picker::{FileEntry, FilePicker, FilePickerResult};
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const ROOT: &str = "/sample";

/// The sample folder at `path`: two folders and three files at the top, files below.
fn folder(path: &str) -> Vec<FileEntry> {
    let dir = |name: &str| FileEntry { name: name.as_bytes().to_vec(), is_dir: true, size: 0 };
    let file = |name: &str, size| FileEntry { name: name.as_bytes().to_vec(), is_dir: false, size };
    let mut entries = if path == ROOT {
        vec![
            dir("Sample folder A"),
            dir("Sample folder B"),
            file("Sample notes.txt", 1_204),
            file("Sample picture.png", 48_310),
            file("Sample program", 912_400),
        ]
    } else {
        (1..=12).map(|i| file(&format!("Sample file {i:02}.txt"), 100 * i)).collect()
    };
    // The picker's own order, so an index here is an index there.
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    entries
}

fn picker(r: Rect, path: &str, theme: &Theme) -> FilePicker {
    FilePicker::new(r, path.as_bytes().to_vec(), folder(path), theme)
}

fn select(p: &mut FilePicker, index: usize) {
    p.key(&KeyInput::new(Key::Home));
    for _ in 0..index {
        p.key(&KeyInput::new(Key::Down));
    }
}

pub struct Page {
    states: Vec<(&'static str, FilePicker)>,
    live: Option<FilePicker>,
    path: String,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: None, path: ROOT.into(), report: String::new() }
    }
    fn result(&mut self, result: FilePickerResult) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        match result {
            FilePickerResult::Active => return false,
            FilePickerResult::Cancelled => self.report = "Cancelled".into(),
            FilePickerResult::Selected(i) => {
                let name = folder(&self.path).get(i).map(|e| String::from_utf8_lossy(&e.name).into_owned()).unwrap_or_default();
                self.report = format!("Chose \u{201c}{name}\u{201d} in {}", self.path);
            }
            FilePickerResult::NavigateDir(i) => {
                let entries = folder(&self.path);
                let name = entries.get(i).map(|e| String::from_utf8_lossy(&e.name).into_owned()).unwrap_or_default();
                self.path = format!("{}/{name}", self.path);
                p.navigate(self.path.as_bytes().to_vec(), folder(&self.path));
                self.report = format!("Opened folder {}", self.path);
            }
            FilePickerResult::NavigatePath(bytes) => {
                let asked = String::from_utf8_lossy(&bytes).trim_end_matches('/').to_string();
                if [ROOT, "/sample/Sample folder A", "/sample/Sample folder B"].contains(&asked.as_str()) {
                    self.path = asked;
                    p.navigate(self.path.as_bytes().to_vec(), folder(&self.path));
                    self.report = format!("Went to {}", self.path);
                } else {
                    p.show_error(b"No such sample folder");
                    self.report = format!("Went to {asked}: no such sample folder");
                }
            }
        }
        true
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "File picker"
    }
    fn about(&self) -> &'static str {
        "Chooses a file to open: a path, the folder's entries, and Open and Cancel."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        let (w, h) = (280, 220);
        l.states();
        let normal = picker(l.cell("Normal", w, h), ROOT, t);
        let mut selected = picker(l.cell("A file selected", w, h), ROOT, t);
        select(&mut selected, 3);
        let mut path = picker(l.cell("Path field focused", w, h), ROOT, t);
        path.key(&KeyInput::new(Key::Tab));
        let mut error = picker(l.cell("Error", w, h), "/sample/missing", t);
        error.show_error(b"Sample error: this folder cannot be read");
        let empty = FilePicker::new(l.cell("Empty folder", w, h), b"/sample/empty".to_vec(), Vec::new(), t);
        let mut scrolled = picker(l.cell("Many entries, scrolled", w, h), "/sample/Sample folder A", t);
        scrolled.scroll(-1);
        let long = FilePicker::new(
            l.cell("Long names in 280", w, h),
            b"/sample/a folder whose path is much longer than the field".to_vec(),
            vec![FileEntry { name: b"A sample file whose name is much longer than the row.txt".to_vec(), is_dir: false, size: 7 }],
            t,
        );
        let small = picker(l.cell("Very small", 180, 110), ROOT, t);
        l.new_row();
        let large = picker(l.cell("Large", l.inner_width(), 320), ROOT, t);
        self.states = vec![
            ("Normal", normal),
            ("A file selected", selected),
            ("Path field focused", path),
            ("Error", error),
            ("Empty folder", empty),
            ("Many entries, scrolled", scrolled),
            ("Long names in 280", long),
            ("Very small", small),
            ("Large", large),
        ];
        // FilePicker has no way to move, so the live copy is made again where it now goes,
        // keeping its folder and selection.
        let area = l.try_it(260);
        let r = Rect::new(area.x, area.y, 480, 260);
        let index = self.live.as_ref().and_then(|p| {
            let name = p.selected_entry()?.name.clone();
            folder(&self.path).iter().position(|e| e.name == name)
        });
        let mut live = picker(r, &self.path, t);
        if let Some(i) = index {
            select(&mut live, i);
        }
        self.live = Some(live);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, p) in &self.states {
            p.draw(fb, theme);
        }
        if let Some(p) = &self.live {
            // FilePicker has no focus state, so it does not show that it has the keyboard.
            p.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        stop.and_then(|_| self.live.as_ref().map(libbui::widget::Widget::rect))
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let Some(p) = self.live.as_mut() else { return Reply::default() };
        let inside = libbui::widget::Widget::rect(p).contains(input.mouse_x, input.mouse_y);
        let result = p.update(input);
        let mut redraw = p.last_update_redraw();
        redraw |= self.result(result);
        Reply { redraw, pressed: (input.mouse_pressed && inside).then_some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        let result = p.key(key);
        let redraw = p.last_update_redraw();
        self.result(result) || redraw
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        let Some(p) = self.live.as_mut() else { return false };
        if !libbui::widget::Widget::rect(p).contains(x, y) {
            return false;
        }
        p.scroll(steps);
        true
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        if let Some(p) = &self.live {
            out.extend(page::nodes_of([("Try it", p)], parent, clip, theme));
        }
        out
    }
}
