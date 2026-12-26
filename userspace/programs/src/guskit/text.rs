//! A text on its way into the drawing: what is typed, where it stands, and how it looks there. It
//! becomes part of the drawing in one step, as the operations `ops` gives; until then `picture` is
//! the drawing with those very operations done, so what shows is what will be drawn.
use super::{canvas::{textures::Paint, Canvas, Point}, collab, layout::SIZES, letters::{Glyphs, Setting}, ttf_font::{CachedFont, Font}, union, Clip};
use libbui::{shortcut::standard, Key, KeyInput};
use libcollab::{coverage, wire::DrawOp};
use std::cell::RefCell;
use std::path::PathBuf;

/// The fonts a text can have, where Breenix keeps its fonts: some for every day, and some for fun.
const FONTS: [(&str, &str); 12] = [
    ("Poppins", "Poppins-Regular.ttf"),
    ("Bangers", "Bangers-Regular.ttf"),
    ("Merriweather", "Merriweather-Regular.ttf"),
    ("Chewy", "Chewy-Regular.ttf"),
    ("Playfair Display", "PlayfairDisplay-Regular.ttf"),
    ("Rubik Bubbles", "RubikBubbles-Regular.ttf"),
    ("Ubuntu Mono", "UbuntuMono-Regular.ttf"),
    ("Schoolbell", "Schoolbell-Regular.ttf"),
    ("Permanent Marker", "PermanentMarker-Regular.ttf"),
    ("Creepster", "Creepster-Regular.ttf"),
    ("Rubik Wet Paint", "RubikWetPaint-Regular.ttf"),
    ("Press Start 2P", "PressStart2P-Regular.ttf"),
];
/// The most characters of one text.
const MOST: usize = 500;
/// The most bytes of letters that one text sends: a session's queue holds twice as many.
pub const SENT: usize = 512 << 10;
/// How many edits Command Z takes back.
const EDITS: usize = 100;
/// What the frame round the text keeps from it, in image pixels.
const PAD: i32 = 6;
/// How far a press moves before it drags the text, and how soon a second one selects a word.
const DRAG: i32 = 3;
const DOUBLE_CLICK_MS: u64 = 500;

pub struct Face {
    pub name: &'static str,
    pub font: Font,
    /// The same font, as the palette draws its name.
    pub drawn: RefCell<CachedFont>,
}
/// The fonts that this machine has, read when the first text needs them.
pub struct Faces { folder: PathBuf, list: Option<Vec<Face>> }
impl Default for Faces { fn default() -> Self { Self::from("/usr/share/fonts") } }
impl Faces {
    pub fn from(folder: impl Into<PathBuf>) -> Self { Self { folder: folder.into(), list: None } }
    pub fn load(&mut self) {
        let face = |(name, file): (&'static str, &str)| {
            let font = Font::parse(&std::fs::read(self.folder.join(file)).ok()?).ok()?;
            Some(Face { name, drawn: RefCell::new(CachedFont::with_default_cache(font.clone())), font })
        };
        if self.list.is_none() { self.list = Some(FONTS.into_iter().filter_map(face).collect()); }
    }
    pub fn list(&self) -> &[Face] { self.list.as_deref().unwrap_or_default() }
    /// The font of that number, and the others after it for what it has no letter for.
    fn first(&self, number: usize) -> Vec<&libfont::Font> {
        let list = self.list();
        list.iter().skip(number).chain(list.iter().take(number)).map(|face| &*face.font).collect()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Edit { Typing, Deleting, Other }

/// What a key did to the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote { Changed, GaveUp, NotMine }

pub struct Text {
    /// The upper left corner of its first line, on the image.
    at: Point,
    chars: Vec<char>,
    cursor: usize,
    anchor: usize,
    /// The x that Up and Down keep to.
    goal: Option<i32>,
    past: Vec<(Vec<char>, usize, usize)>,
    future: Vec<(Vec<char>, usize, usize)>,
    last: Edit,
    /// The numbers of its font and its size.
    font: usize,
    size: usize,
    canvas: (usize, usize),
    setting: Setting,
    glyphs: Glyphs,
    /// What the letters cover, and how much of each pixel there.
    ink: Option<(Clip, Vec<u8>)>,
    /// The last press: when, where, and what a drag moves the text from.
    press: Option<(u64, Point, Point)>,
    held: bool,
    /// The drawing and the paint that the last of the three was made from.
    shown: Option<(Canvas, Paint, Canvas)>,
}
impl Text {
    /// An empty text with its caret at a point of an image. `None` on a machine with no font.
    pub fn new((x, y): Point, canvas: (usize, usize), faces: &Faces, font: usize, size: usize) -> Option<Self> {
        let fonts = faces.first(font);
        if fonts.is_empty() { return None; }
        let setting = Setting::new(&[], &fonts, SIZES[size], canvas.0 as i32);
        let mut text = Self {
            at: (x, y - setting.line / 2), chars: Vec::new(), cursor: 0, anchor: 0, goal: None, past: Vec::new(), future: Vec::new(), last: Edit::Other,
            font, size, canvas, setting, glyphs: Glyphs::new(), ink: None, press: None, held: false, shown: None,
        };
        text.set(faces);
        Some(text)
    }
    /// Give it another font or size.
    pub fn restyle(&mut self, faces: &Faces, font: usize, size: usize) {
        if (font, size) == (self.font, self.size) { return; }
        (self.font, self.size) = (font, size);
        self.glyphs.clear();
        self.set(faces);
    }
    /// Set the letters, and keep them on the image as far as they fit, or else the caret's line.
    fn set(&mut self, faces: &Faces) {
        let (w, h) = (self.canvas.0 as i32, self.canvas.1 as i32);
        self.setting = Setting::new(&self.chars, &faces.first(self.font), SIZES[self.size], w);
        let (line, high) = (self.setting.line, self.setting.height);
        self.at.0 = self.at.0.clamp(0, w - self.setting.width);
        self.at.1 = if high <= h { self.at.1.clamp(0, h - high) } else {
            let top = self.setting.carets[self.cursor].1 * line;
            self.at.1.clamp(-top, (h - line - top).max(-top))
        };
        self.ink(faces);
    }
    fn ink(&mut self, faces: &Faces) {
        self.ink = self.setting.draw(&faces.first(self.font), SIZES[self.size], self.at, self.canvas, &mut self.glyphs);
        self.shown = None;
    }

    /// What it takes to draw it, a part at a time where it is much; none if it has no letters. An
    /// error says that it takes more than `most` bytes.
    pub fn ops(&self, paint: Paint, most: usize) -> Result<Vec<DrawOp>, &'static str> {
        let Some((area, levels)) = &self.ink else { return Ok(Vec::new()) };
        let width = area.w as usize;
        let (mut ops, mut rest, mut sent) = (Vec::new(), vec![(0, area.h as usize)], 0);
        while let Some((from, to)) = rest.pop() {
            let coverage = coverage::pack(&levels[from * width..to * width]);
            if coverage.len() > coverage::MAX_BYTES && to - from > 1 {
                let middle = (from + to) / 2;
                rest.extend([(middle, to), (from, middle)]);
                continue;
            }
            sent += coverage.len();
            if sent > most { return Err("That is too much text: make it smaller, or press Escape to give it up"); }
            // The session gives each its gesture as it leaves.
            ops.push(DrawOp::Letters {
                gesture: 0, texture: paint.texture, color: paint.color,
                x: area.x as i16, y: (area.y + from as i32) as i16, width: width as u16, height: (to - from) as u16, coverage: coverage.into(),
            });
        }
        Ok(ops)
    }
    /// Bring `picture` up to date with the drawing under it and the paint.
    pub fn show(&mut self, drawing: &Canvas, paint: Paint) {
        if self.shown.as_ref().is_some_and(|(under, with, _)| under.is(drawing) && *with == paint) { return; }
        let mut picture = drawing.clone();
        for op in self.ops(paint, SENT).unwrap_or_default() { collab::draw(&mut picture, &op); }
        self.shown = Some((drawing.clone(), paint, picture));
    }
    /// The drawing with the text on it.
    pub fn picture(&self) -> Option<&Canvas> { self.shown.as_ref().map(|(_, _, picture)| picture) }

    /// The frame round it, in which a press is the text's own.
    pub fn frame(&self) -> Clip {
        let s = &self.setting;
        Clip::new(self.at.0 - PAD, self.at.1 - PAD, s.width.max(SIZES[self.size] / 4) + 2 * PAD, s.height + 2 * PAD)
    }
    /// The part of the image that it and its frame take.
    pub fn bounds(&self) -> Clip {
        let f = self.frame();
        self.ink.as_ref().map(|(area, _)| *area).into_iter().fold(Clip::new(f.x - 1, f.y - 1, f.w + 2, f.h + 2), union)
    }
    /// The caret, while nothing is selected.
    pub fn caret(&self) -> Option<Clip> {
        if self.selection().is_some() { return None; }
        let ((x, row), line) = (self.setting.carets[self.cursor], self.setting.line);
        let w = (SIZES[self.size] / 20).clamp(1, 6);
        Some(Clip::new(self.at.0 + x - w / 2, self.at.1 + row * line, w, line))
    }
    /// What is selected, a rectangle for each line.
    pub fn selected(&self) -> Vec<Clip> {
        let Some((from, to)) = self.selection() else { return Vec::new() };
        let (carets, line) = (&self.setting.carets, self.setting.line);
        let mut rows: Vec<Clip> = Vec::new();
        for i in from..to {
            let ((x, row), (next, below)) = (carets[i], carets[i + 1]);
            // The end of a line shows as a little space, inside the frame.
            let end = if below == row { next } else { (x + SIZES[self.size] / 4).min(self.setting.width + PAD - 1) };
            let cell = Clip::new(self.at.0 + x, self.at.1 + row * line, (end - x).max(0), line);
            match rows.last_mut().filter(|r| r.y == cell.y) { Some(r) => r.w = cell.x + cell.w - r.x, None => rows.push(cell) }
        }
        rows
    }
    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.cursor != self.anchor).then(|| (self.cursor.min(self.anchor), self.cursor.max(self.anchor)))
    }
    pub fn cursor(&self) -> usize { self.cursor }
    pub fn text(&self) -> String { self.chars.iter().collect() }

    // ---- Editing ----

    /// Put `value` in the place of the selection, as much of it as there is room for.
    fn put(&mut self, edit: Edit, value: &str, faces: &Faces) -> bool {
        let (from, to) = self.selection().unwrap_or((self.cursor, self.cursor));
        let value = value.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}'], "\n").replace('\t', " ");
        let room = MOST - (self.chars.len() - (to - from));
        let new: Vec<char> = value.chars().filter(|c| *c == '\n' || !c.is_control()).take(room).collect();
        if new.is_empty() && (from == to || !value.is_empty()) { return false; }
        if edit == Edit::Other || edit != self.last {
            if self.past.len() == EDITS { self.past.remove(0); }
            self.past.push((self.chars.clone(), self.cursor, self.anchor));
        }
        self.future.clear();
        self.last = edit;
        self.cursor = from + new.len();
        self.anchor = self.cursor;
        self.chars.splice(from..to, new);
        self.set(faces);
        true
    }
    pub fn type_in(&mut self, value: &str, faces: &Faces) -> bool { self.goal = None; self.put(Edit::Typing, value, faces) }
    fn step(&mut self, back: bool, faces: &Faces) {
        let (from, to) = if back { (&mut self.past, &mut self.future) } else { (&mut self.future, &mut self.past) };
        let Some((chars, cursor, anchor)) = from.pop() else { return };
        to.push((std::mem::replace(&mut self.chars, chars), self.cursor, self.anchor));
        (self.cursor, self.anchor, self.last) = (cursor, anchor, Edit::Other);
        self.set(faces);
    }
    /// A key, as the desktop's text fields take it: typing comes as text. `paste` gives what is on
    /// the clipboard, and `copy` puts something there.
    pub fn key(&mut self, input: &KeyInput<'_>, faces: &Faces, paste: impl FnOnce() -> Option<String>, copy: impl FnOnce(&str) -> bool) -> Wrote {
        // Command goes by lines and Option by words; Control works as Command.
        let line = input.logo || input.ctrl;
        let word = input.alt && !line;
        let len = self.chars.len();
        let goal = self.goal.take();
        let copied = |text: &Self| text.selection().is_some_and(|(from, to)| copy(&text.chars[from..to].iter().collect::<String>()));
        if standard::UNDO.matches(input) || standard::REDO.matches(input) { self.step(standard::UNDO.matches(input), faces); return Wrote::Changed; }
        if standard::SELECT_ALL.matches(input) { (self.anchor, self.cursor, self.last) = (0, len, Edit::Other); return Wrote::Changed; }
        if standard::COPY.matches(input) { copied(self); return Wrote::Changed; }
        // What the clipboard refused stays in the text.
        if standard::CUT.matches(input) { if copied(self) { self.put(Edit::Other, "", faces); } return Wrote::Changed; }
        if standard::PASTE.matches(input) { if let Some(text) = paste() { self.put(Edit::Other, &text, faces); } return Wrote::Changed; }
        let to = match input.key {
            Key::Escape => return Wrote::GaveUp,
            Key::Enter => { self.put(Edit::Other, "\n", faces); return Wrote::Changed; }
            Key::Tab => return Wrote::Changed,
            Key::Backspace | Key::Delete => {
                let back = input.key == Key::Backspace;
                if self.selection().is_none() {
                    self.anchor = match (line, word) {
                        (true, _) => self.end(back),
                        (_, true) => self.word_stop(!back),
                        _ if back => self.cursor.saturating_sub(1),
                        _ => (self.cursor + 1).min(len),
                    };
                }
                self.put(if line || word { Edit::Other } else { Edit::Deleting }, "", faces);
                return Wrote::Changed;
            }
            Key::Up if line => 0,
            Key::Down if line => len,
            Key::Up | Key::Down => {
                let (x, row) = self.setting.carets[self.cursor];
                let x = goal.unwrap_or(x);
                self.goal = Some(x);
                let row = if input.key == Key::Up { row - 1 } else { row + 1 };
                if row < 0 { 0 } else if row > self.setting.carets[len].1 { len } else { self.setting.at((x, row * self.setting.line)) }
            }
            Key::Home => self.end(true),
            Key::End => self.end(false),
            Key::Left if line => self.end(true),
            Key::Right if line => self.end(false),
            Key::Left | Key::Right if word => self.word_stop(input.key == Key::Right),
            Key::Left => match self.selection().filter(|_| !input.shift) { Some((from, _)) => from, None => self.cursor.saturating_sub(1) },
            Key::Right => match self.selection().filter(|_| !input.shift) { Some((_, to)) => to, None => (self.cursor + 1).min(len) },
            _ => return Wrote::NotMine,
        };
        self.cursor = to;
        if !input.shift { self.anchor = to; }
        self.last = Edit::Other;
        Wrote::Changed
    }
    /// The start or the end of the caret's line.
    fn end(&self, start: bool) -> usize {
        let carets = &self.setting.carets;
        let row = carets[self.cursor].1;
        if start { carets.iter().position(|c| c.1 == row) } else { carets.iter().rposition(|c| c.1 == row) }.unwrap_or(self.cursor)
    }
    /// Where Option Left or Right lands: a word's start, or its end.
    fn word_stop(&self, forward: bool) -> usize {
        let (chars, mut at) = (&self.chars, self.cursor);
        if forward {
            while at < chars.len() && !in_word(chars[at]) { at += 1; }
            while at < chars.len() && in_word(chars[at]) { at += 1; }
        } else {
            while at > 0 && !in_word(chars[at - 1]) { at -= 1; }
            while at > 0 && in_word(chars[at - 1]) { at -= 1; }
        }
        at
    }

    // ---- The pointer ----

    /// A press inside the frame: the caret goes there, from where it is with Shift, and a second
    /// press selects the word.
    pub fn press(&mut self, now_ms: u64, (x, y): Point, shift: bool) {
        let to = self.setting.at((x - self.at.0, y - self.at.1));
        let near = |&(then, (px, py), _): &(u64, Point, Point)| now_ms.saturating_sub(then) <= DOUBLE_CLICK_MS && (x - px).abs().max((y - py).abs()) <= DRAG;
        let again = self.press.as_ref().is_some_and(near);
        self.cursor = to;
        if !shift { self.anchor = to; }
        if again && !self.chars.is_empty() {
            let of = |i: usize| in_word(self.chars[i]);
            let at = to.min(self.chars.len() - 1);
            let (mut from, mut to) = (at, at + 1);
            while from > 0 && of(from - 1) == of(at) { from -= 1; }
            while to < self.chars.len() && of(to) == of(at) { to += 1; }
            (self.anchor, self.cursor) = (from, to);
        }
        // A third press is a first one again.
        self.press = Some((if again { 0 } else { now_ms }, (x, y), self.at));
        (self.held, self.goal, self.last) = (true, None, Edit::Other);
    }
    /// The pointer moves with the button held: the text goes with it, some of it always on the image.
    /// Returns whether it moved.
    pub fn drag(&mut self, (x, y): Point, faces: &Faces) -> bool {
        let Some((_, (px, py), from)) = self.press.filter(|_| self.held) else { return false };
        if (x - px).abs().max((y - py).abs()) <= DRAG && self.at == from { return false; }
        let half = self.setting.line / 2;
        let keep = |v: i32, size: i32, room: usize| v.min(room as i32 - half).max(half - size);
        let to = (keep(from.0 + x - px, self.setting.width.max(half), self.canvas.0), keep(from.1 + y - py, self.setting.height, self.canvas.1));
        if to == self.at { return false; }
        // A press that drags is not half of a double-click.
        self.press = Some((0, (px, py), from));
        self.at = to;
        self.ink(faces);
        true
    }
    pub fn release(&mut self) { self.held = false; }
}
fn in_word(c: char) -> bool { c.is_alphanumeric() || c == '_' }
