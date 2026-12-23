//! Drag and drop: libbui::drag.
use libbui::drag::{self, Drag, DragEvent, DragLabel};
use libbui::tree::{Node, Role};
use libbui::widget::file_browser::Kind;
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, Layout, Reply};

const FILES: [&str; 3] = ["Sample notes.txt", "Sample photo.png", "Sample list.csv"];
const KINDS: [Kind; 3] = [Kind::Text, Kind::Image, Kind::Text];
/// The drop targets; a drop on the second copies, as a drop on another disk does.
const FOLDERS: [&str; 2] = ["Sample folder A", "Backup disk"];
/// The row an emptied list shows, to start over.
const RESTORE: &str = "Put the files back";
const FILE_W: i32 = 180;
const FILE_H: i32 = 32;
const FOLDER_W: i32 = 150;
const FOLDER_H: i32 = 52;
const GAP: i32 = 8;

pub struct Page {
    /// Where each sample label's pointer is, with its label and cell.
    labels: Vec<(&'static str, Rect, (i32, i32), DragLabel<'static>)>,
    target: Rect,
    area: Rect,
    /// The part of `area` the window shows: a drop lands only here, so a release past the
    /// window's edge cancels even over a folder scrolled out of view.
    shown: Rect,
    /// Where the list's rows are; the files still in the list fill them from the top.
    files: [Rect; 3],
    /// Which files were moved into the first folder.
    moved: [bool; 3],
    /// A press on the row that puts the moved files back.
    restoring: bool,
    folders: [Rect; 2],
    held: [usize; 2],
    drag: Drag<usize>,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        let none = Rect::new(0, 0, 0, 0);
        Self {
            labels: Vec::new(),
            target: none,
            area: none,
            shown: none,
            files: [none; 3],
            moved: [false; 3],
            restoring: false,
            folders: [none; 2],
            held: [0; 2],
            drag: Drag::default(),
            report: String::new(),
        }
    }
    /// The folder under the pointer while a drag is under way, where the window shows it.
    fn under(&self) -> Option<usize> {
        let (x, y) = self.drag.at()?;
        if !self.shown.contains(x, y) {
            return None;
        }
        self.folders.iter().position(|f| f.contains(x, y))
    }
    /// The files still in the list, each with its row.
    fn listed(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        (0..FILES.len()).filter(|&i| !self.moved[i]).zip(self.files)
    }
    fn label(&self) -> Option<((i32, i32), DragLabel<'static>)> {
        let at = self.drag.at()?;
        let file = *self.drag.payload()?;
        Some((at, DragLabel { icon: Some(KINDS[file]), name: FILES[file], count: 1, copying: self.under() == Some(1) }))
    }
}

/// A tile: a rounded box with a name, and a line under it when there is one.
fn tile(fb: &mut Surface, r: Rect, name: &str, under: Option<&str>, lifted: bool, theme: &Theme) {
    page::round(fb, r, theme.radius, theme.border);
    let fill = if lifted { theme.widget_bg_active } else { theme.widget_bg };
    page::round(fb, r.inset(1), theme.radius - 1, fill);
    let size = theme.text.small;
    let (em, gap) = (page::em(size), 6);
    let lines = if under.is_some() { 2 * em + gap } else { em };
    let mut y = r.y + (r.h - lines) / 2;
    let text = page::fit(name, r.w - 20, size, theme);
    libbui::text::draw_text_at(fb, text.as_bytes(), r.x + 10, y, size, theme.text_primary, theme);
    if let Some(under) = under {
        y += em + gap;
        let text = page::fit(under, r.w - 20, size, theme);
        libbui::text::draw_text_at(fb, text.as_bytes(), r.x + 10, y, size, theme.text_secondary, theme);
    }
}

fn items(n: usize) -> String {
    match n {
        0 => "Empty".into(),
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Drag and drop"
    }
    fn about(&self) -> &'static str {
        "Move items to a new place: a label follows the pointer, and an outline marks the target."
    }
    fn lay(&mut self, l: &mut Layout) {
        l.states();
        // Each label's pointer sits up and left of its cell, so the label fills the cell.
        let at = |r: Rect| (r.x - 12, r.y - 10);
        let one = l.cell("One item", 160, 26);
        let many = l.cell("Three items, copying", 160, 26);
        self.labels = vec![
            ("One item", one, at(one), DragLabel { icon: Some(Kind::Text), name: "Sample notes.txt", count: 1, copying: false }),
            ("Three items, copying", many, at(many), DragLabel { icon: Some(Kind::Folder), name: "Sample notes.txt", count: 3, copying: true }),
        ];
        // Text only, for what has no icon.
        let bare = l.cell("No icon", 160, 26);
        self.labels.push(("No icon", bare, at(bare), DragLabel { icon: None, name: "Sample text", count: 1, copying: false }));
        // The longest label, where the column has room for it; in a narrower one it would turn
        // to the pointer's left, as it does by a window's right edge.
        let longest = drag::LABEL_MAX + 2 * l.theme.space.m + 2;
        if l.inner_width() >= longest {
            // Two of the columns above, where they fit, so the target lines up with the third.
            let span = longest.max(340).min(l.inner_width());
            let long = l.cell("A long name, shortened", span, 26);
            let name = "Sample quarterly report with a very long name, final version.txt";
            self.labels.push(("A long name, shortened", long, at(long), DragLabel { icon: Some(Kind::Text), name, count: 1, copying: false }));
        }
        self.target = l.cell("Drop target", FOLDER_W, FOLDER_H);
        let w = l.inner_width();
        let files_h = 3 * FILE_H + 2 * GAP;
        let beside = w >= FILE_W + 2 * GAP + FOLDER_W;
        let h = if beside { files_h.max(2 * FOLDER_H + GAP) } else { files_h + 2 * GAP + 2 * FOLDER_H + GAP };
        let area = l.try_it(h);
        self.area = area;
        self.shown = area.intersection(l.view());
        let fw = FILE_W.min(area.w);
        for (i, f) in self.files.iter_mut().enumerate() {
            *f = Rect::new(area.x, area.y + i as i32 * (FILE_H + GAP), fw, FILE_H);
        }
        let (x, y) = if beside { (area.x + fw + 2 * GAP, area.y) } else { (area.x, area.y + files_h + 2 * GAP) };
        let dw = FOLDER_W.min(area.w);
        for (i, f) in self.folders.iter_mut().enumerate() {
            *f = Rect::new(x, y + i as i32 * (FOLDER_H + GAP), dw, FOLDER_H);
        }
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for (_, _, at, label) in &self.labels {
            drag::draw_drag_label(fb, *at, label, theme);
        }
        tile(fb, self.target, "Sample folder A", Some("Empty"), false, theme);
        drag::draw_drop_target(fb, self.target, theme);
        let lifted = self.drag.payload().copied();
        for (i, f) in self.listed() {
            tile(fb, f, FILES[i], None, lifted == Some(i), theme);
        }
        if self.moved == [true; 3] {
            tile(fb, self.files[0], RESTORE, None, self.restoring, theme);
        }
        let under = self.under();
        for (i, f) in self.folders.iter().enumerate() {
            tile(fb, *f, FOLDERS[i], Some(&items(self.held[i])), false, theme);
            if under == Some(i) {
                drag::draw_drop_target(fb, *f, theme);
            }
        }
        if let Some((at, label)) = self.label() {
            drag::draw_drag_label(fb, at, &label, theme);
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        if stop.is_none() {
            self.drag.cancel();
        }
        stop.map(|_| self.files[0])
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut pressed = None;
        if input.mouse_pressed {
            let on = self.listed().find(|(_, f)| f.contains(input.mouse_x, input.mouse_y));
            if let Some((i, _)) = on {
                self.drag.arm((input.mouse_x, input.mouse_y), i);
                pressed = Some(0);
            }
        }
        if self.moved == [true; 3] {
            let over = self.files[0].contains(input.mouse_x, input.mouse_y);
            if input.mouse_pressed && over {
                self.restoring = true;
                return Reply { redraw: true, pressed: Some(0) };
            }
            if !input.mouse_down && core::mem::take(&mut self.restoring) {
                if over {
                    (self.moved, self.held[0]) = ([false; 3], 0);
                    self.report = "Put the files back in the list".into();
                }
                return Reply { redraw: true, pressed: None };
            }
        }
        let armed = self.drag.is_armed();
        match self.drag.update(input, self.shown) {
            DragEvent::Started => self.report = "Dragging; Escape or a release outside the area cancels".into(),
            DragEvent::Dropped { payload, at } => {
                self.report = match self.folders.iter().position(|f| f.contains(at.0, at.1)) {
                    Some(0) => {
                        self.held[0] += 1;
                        self.moved[payload] = true;
                        format!("Moved {} to {}", FILES[payload], FOLDERS[0])
                    }
                    Some(_) => {
                        self.held[1] += 1;
                        format!("Copied {} to {}", FILES[payload], FOLDERS[1])
                    }
                    None => format!("Dropped {} where nothing takes it", FILES[payload]),
                };
            }
            DragEvent::Cancelled => self.report = "Cancelled: released outside the area".into(),
            DragEvent::None if armed && !input.mouse_down => {
                self.report = "A click, not a drag: the pointer moved under 4 units".into();
            }
            _ => {}
        }
        Reply { redraw: true, pressed }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if key.key == Key::Escape && matches!(self.drag.cancel(), DragEvent::Cancelled) {
            self.report = "Cancelled with Escape".into();
            return true;
        }
        false
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for (caption, r, _, label) in &self.labels {
            out.push(page::node(page::key(parent, caption), parent, Role::Status, &label.text(), *r, clip));
        }
        out.push(page::node(page::key(parent, "Drop target"), parent, Role::Listitem, "Sample folder A", self.target, clip));
        let view = page::key(parent, "Try it");
        out.push(page::node(view.clone(), parent, Role::Canvas, "Files and folders", self.area, clip));
        for (i, f) in self.listed() {
            out.push(page::node(format!("{view}/file-{}", i + 1), &view, Role::Listitem, FILES[i], f, clip));
        }
        if self.moved == [true; 3] {
            out.push(page::node(format!("{view}/restore"), &view, Role::Button, RESTORE, self.files[0], clip));
        }
        let under = self.under();
        for (i, f) in self.folders.iter().enumerate() {
            let mut n = page::node(format!("{view}/folder-{}", i + 1), &view, Role::Listitem, FOLDERS[i], *f, clip);
            if under == Some(i) {
                n.flags.push(libbui::tree::Flag::Hovered);
            }
            out.push(n);
        }
        if let Some((at, label)) = self.label() {
            let surface = Rect::new(0, 0, clip.right(), clip.bottom());
            out.push(drag::drag_label_node(&format!("{view}/label"), Some(&view), at, &label, surface, theme));
        }
        out
    }
}
