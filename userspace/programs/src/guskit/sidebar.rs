//! The sidebar down the window's left edge, while a file names the user group (`members`): for each member, oneself
//! first, the drawings that are open there, and on each a round avatar for everybody who looks at it. It has the look
//! of the file manager's sidebar. `group` says what is in it.
use super::{libgfx, Color, Rect, Surface, Theme};
use libbui::{drawing, text, tree::{Flag, Node, Role}, widget::file_browser::icons::{self, mix, Icon, Palette}};
use serde_json::{json, Value};

/// An avatar, how far the next one lies over it, and the edge that keeps the two apart; at most so many stand in a row.
const FACE: i32 = 18;
const OVER: i32 = 4;
const EDGE: i32 = 2;
const FACES: usize = 4;
/// The drawing's icon, a heading's height, and a line's of a note.
const ICON: i32 = 16;
const HEADING: i32 = 16;
const LINE: i32 = 15;

/// Who looks at a drawing, as its avatar shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face { pub name: String, pub color: [u8; 3] }
/// A drawing by its member's place in the file and the number that it has there.
pub type Place = (usize, u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// A member's name, over the drawings.
    Member,
    /// A member who is not there: one dimmed line.
    Away,
    Drawing { place: Place, faces: Vec<Face>, shown: bool },
    /// Why a member's drawings are not here, and what to do.
    Note,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row { pub item: Item, pub text: String }
impl Row {
    pub fn new(item: Item, text: impl Into<String>) -> Self { Self { item, text: text.into() } }
}

/// What the sidebar shows, and the row under the pointer.
#[derive(Default)]
pub struct Sidebar {
    rows: Vec<Row>,
    over: Option<Place>,
    /// The drawing that a press is on.
    held: Option<Place>,
}
impl Sidebar {
    /// Show those; returns whether anything changed.
    pub fn show(&mut self, rows: Vec<Row>) -> bool {
        let changed = rows != self.rows;
        self.rows = rows;
        changed
    }
    /// Each row's place under one another in `r`, in logical units.
    fn places(&self, r: Rect, theme: &Theme) -> Vec<Rect> {
        let mut y = r.y;
        self.rows.iter().enumerate().map(|(i, row)| {
            let (over, h, under) = match &row.item {
                Item::Member | Item::Away => (if i == 0 { theme.space.l } else { theme.space.m }, HEADING, theme.space.s),
                Item::Drawing { .. } => (0, theme.sidebar.row_height, 0),
                Item::Note => (theme.space.xs, LINE * lines(&row.text, r, theme).len() as i32, theme.space.s),
            };
            y += over;
            let at = Rect::new(r.x + theme.space.s, y, r.w - 2 * theme.space.s - theme.border_width, h);
            y += h + under;
            at
        }).collect()
    }
    fn at(&self, r: Rect, x: i32, y: i32, theme: &Theme) -> Option<Place> {
        self.rows.iter().zip(self.places(r, theme)).find(|(_, at)| at.contains(x, y)).and_then(|(row, _)| match row.item { Item::Drawing { place, .. } => Some(place), _ => None })
    }
    /// The pointer is there, or left; returns whether that shows.
    pub fn hover(&mut self, r: Rect, at: Option<(i32, i32)>, theme: &Theme) -> bool {
        let over = at.and_then(|(x, y)| self.at(r, x, y, theme));
        std::mem::replace(&mut self.over, over) != over
    }
    pub fn press(&mut self, r: Rect, (x, y): (i32, i32), theme: &Theme) { self.held = self.at(r, x, y, theme); }
    pub fn holds(&self) -> bool { self.held.is_some() }
    /// The button is up; returns the drawing that was clicked.
    pub fn release(&mut self, r: Rect, (x, y): (i32, i32), theme: &Theme) -> Option<Place> {
        let held = self.held.take()?;
        (self.at(r, x, y, theme) == Some(held)).then_some(held)
    }

    pub fn draw(&self, fb: &mut Surface, r: Rect, theme: &Theme) {
        let back = theme.sidebar.back;
        drawing::fill_rect(fb, r.x, r.y, r.w, r.h, back);
        drawing::fill_rect(fb, r.right() - 1, r.y, 1, r.h, theme.separator);
        for (row, at) in self.rows.iter().zip(self.places(r, theme)) {
            if at.y >= r.bottom() { break; }
            let x = at.x + theme.space.m;
            let put = |fb: &mut Surface, words: &str, x: i32, at: &Rect, right: i32, size: f32, color: Color| {
                let words = text::fit(words, right - x, size, theme);
                text::draw_label_at(fb, words.as_bytes(), x, at, size, color, theme);
            };
            match &row.item {
                Item::Member => put(fb, &row.text, x, &at, at.right(), theme.text.caption, theme.text_secondary),
                Item::Away => put(fb, &row.text, x, &at, at.right(), theme.text.caption, mix(back, theme.text_secondary, 190)),
                Item::Note => for (i, line) in lines(&row.text, r, theme).iter().enumerate() {
                    put(fb, line, x, &Rect::new(at.x, at.y + i as i32 * LINE, at.w, LINE), at.right(), theme.text.small, theme.text_secondary);
                },
                Item::Drawing { place, faces, shown } => {
                    let ground = if *shown { theme.selected_soft } else if self.over == Some(*place) { mix(back, theme.text_primary, 16) } else { back };
                    if ground != back { drawing::rounded_rect(fb, at.x, at.y, at.w, at.h, theme.radius, ground); }
                    icons::draw(fb, Icon::Image, x, at.y + (at.h - ICON) / 2, ICON, &Palette::of(theme));
                    let faces = &faces[..faces.len().min(FACES)];
                    let step = FACE - OVER;
                    let first = at.right() - theme.space.s - if faces.is_empty() { 0 } else { FACE + (faces.len() as i32 - 1) * step };
                    put(fb, &row.text, x + ICON + theme.space.m, &at, first - theme.space.s, theme.text.body, theme.text_primary);
                    for (i, face) in faces.iter().enumerate() {
                        avatar(fb, Rect::new(first + i as i32 * step, at.y + (at.h - FACE) / 2, FACE, FACE), face, (i > 0).then_some(ground), theme);
                    }
                }
            }
        }
    }
    /// The semantic nodes, in logical units: `member-` and its place in the group shown, and `drawing-` with the
    /// member's place in the file and the drawing's number.
    pub fn nodes(&self, r: Rect, theme: &Theme) -> Vec<Node> {
        let node = |key: String, role, name: &str, value: Value, at: Rect, parent: &str| Node { key, parent: Some(parent.into()), role, name: name.into(), value, bounds: at.as_tree_rect(), clip: at.intersection(r).as_tree_rect(), flags: vec![Flag::Enabled, Flag::Visible] };
        let mut nodes = vec![node("sidebar".into(), Role::List, "Drawings", Value::Null, r, "root")];
        let mut members = 0;
        for (i, (row, at)) in self.rows.iter().zip(self.places(r, theme)).enumerate() {
            nodes.push(match &row.item {
                Item::Member | Item::Away => {
                    members += 1;
                    node(format!("member-{}", members - 1), Role::Label, &row.text, json!({"away": row.item == Item::Away}), at, "sidebar")
                }
                Item::Note => node(format!("note-{i}"), Role::Text, &row.text, Value::Null, at, "sidebar"),
                Item::Drawing { place, faces, shown } => {
                    let here: Vec<_> = faces.iter().map(|face| face.name.as_str()).collect();
                    let mut n = node(format!("drawing-{}-{}", place.0, place.1), Role::Listitem, &row.text, json!({"here": here}), at, "sidebar");
                    if *shown { n.flags.push(Flag::Selected); }
                    if self.over == Some(*place) { n.flags.push(Flag::Hovered); }
                    n
                }
            });
        }
        nodes
    }
}
/// A note's lines, in the sidebar's width.
fn lines(note: &str, r: Rect, theme: &Theme) -> Vec<String> { text::wrap(note, r.w - 2 * (theme.space.s + theme.space.m), theme.text.small, theme) }
/// A disc in the member's color with the first letter of the name, and an edge of the ground on the one that it lies over.
fn avatar(fb: &mut Surface, at: Rect, face: &Face, over: Option<Color>, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    let mut disc = |by: i32, color| libgfx::smooth::disc(fb, (at.x - by) * s, (at.y - by) * s, (at.w + 2 * by) * s, color);
    if let Some(ground) = over { disc(EDGE, ground); }
    disc(0, Color::rgb(face.color[0], face.color[1], face.color[2]));
    let letter: String = face.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    text::draw_in(fb, &letter, &at, text::Align::Center, theme.text.caption, Color::rgb(255, 255, 255), theme);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_is_a_press_and_a_release_on_the_same_drawing() {
        let (theme, r) = (&Theme::current(), Rect::new(0, 20, 196, 600));
        let mut sidebar = Sidebar::default();
        let drawing = |place, name: &str| Row::new(Item::Drawing { place, faces: Vec::new(), shown: false }, name);
        let rows = vec![Row::new(Item::Member, "Alex"), drawing((0, 1), "fish.png"), Row::new(Item::Member, "Sam"), drawing((1, 1), "Untitled"), Row::new(Item::Away, "Kim is away"),
            Row::new(Item::Member, "Pat"), Row::new(Item::Note, "Pat has a newer Gus Kit. Update this one to see the drawings.")];
        assert!(sidebar.show(rows.clone()) && !sidebar.show(rows));
        let places = sidebar.places(r, theme);
        // One under the other, inside the sidebar, and a note takes the lines that it needs.
        assert!(places.windows(2).all(|p| p[0].bottom() <= p[1].y) && places.iter().all(|at| at.x >= r.x && at.right() < r.right()));
        assert!(places[6].h >= 2 * LINE);
        let at = |i: usize| (places[i].x + 5, places[i].y + places[i].h / 2);
        assert!(sidebar.hover(r, Some(at(1)), theme) && !sidebar.hover(r, Some(at(1)), theme) && sidebar.hover(r, None, theme));
        for (from, to, clicked) in [(1, 1, Some((0, 1))), (1, 3, None), (3, 3, Some((1, 1))), (0, 0, None), (4, 4, None), (6, 6, None)] {
            sidebar.press(r, at(from), theme);
            assert_eq!((sidebar.release(r, at(to), theme), sidebar.holds()), (clicked, false));
        }
    }
}
