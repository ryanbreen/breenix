//! The sidebar down the window's left edge, while a file names the user group (`members`): for each member, oneself
//! first, the drawings that are open there, and on each a round avatar for everybody who looks at it. It has the look
//! of the file manager's sidebar. `group` says what is in it. With more rows than room it scrolls.
use super::{libgfx, Color, Rect, Surface, Theme};
use libbui::{drawing, text, tree::{Flag, Node, Role}, widget::{file_browser::icons::{self, mix, Icon, Palette}, scroll_bar::ScrollBar, scroll_view::ScrollView}, InputState};
use serde_json::{json, Value};

/// An avatar, and how far the next one stands from it; at most so many stand in a row.
const FACE: i32 = 18;
const BESIDE: i32 = 2;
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
pub struct Sidebar {
    rows: Vec<Row>,
    /// How far the rows are scrolled, and the bar for it while there are more than it has room for.
    pub scroll: ScrollView,
    /// The pointer, while it is over the sidebar.
    pointer: Option<(i32, i32)>,
    over: Option<Place>,
    /// The drawing that a press is on.
    held: Option<Place>,
}
impl Default for Sidebar {
    fn default() -> Self { Self { rows: Vec::new(), scroll: ScrollView::new(Rect::new(0, 0, 0, 0)), pointer: None, over: None, held: None } }
}
impl Sidebar {
    /// Show those in `r`; returns whether anything changed.
    pub fn show(&mut self, rows: Vec<Row>, r: Rect, theme: &Theme) -> bool {
        if rows == self.rows { return false; }
        let front = |rows: &[Row]| rows.iter().find_map(|row| match row.item { Item::Drawing { place, shown: true, .. } => Some(place), _ => None });
        let (before, after) = (front(&self.rows), front(&rows));
        self.rows = rows;
        self.lay_out(r, theme);
        // Another drawing in front comes into view, with the name that it is the first below, and else the rows stay
        // where the user has them.
        let at = self.rows.iter().position(|row| matches!(row.item, Item::Drawing { shown: true, .. })).filter(|_| before != after);
        if let Some(i) = at {
            let places = self.places_in(Rect::new(0, 0, self.scroll.view().w, 0), theme);
            let top = if i > 0 && self.rows[i - 1].item == Item::Member { places[i - 1].y - theme.space.m } else { places[i].y };
            self.scroll.reveal(Rect::new(0, top, 1, places[i].bottom() - top));
            self.look_under(r, theme);
        }
        true
    }
    /// The rows have `r` from now on. They stay scrolled as far as they reach.
    pub fn lay_out(&mut self, r: Rect, theme: &Theme) {
        // The rule at the right edge stays.
        self.scroll.set_rect(Rect::new(r.x, r.y, r.w - theme.border_width, r.h));
        let foot = |w| self.places_in(Rect::new(r.x, 0, w, r.h), theme).last().map_or(0, |at| at.bottom() + theme.space.m);
        // A bar takes room, and a note then more lines.
        let height = Some(foot(r.w)).filter(|&h| h <= r.h).unwrap_or_else(|| foot(r.w - ScrollBar::DEFAULT_WIDTH));
        self.scroll.set_content(0, height);
        self.look_under(r, theme);
    }
    /// Another row can be under the pointer.
    fn look_under(&mut self, r: Rect, theme: &Theme) { self.over = self.pointer.and_then(|(x, y)| self.at(r, x, y, theme)); }
    /// Whether the pointer is over the sidebar, which then has the wheel.
    pub fn is_under(&self) -> bool { self.pointer.is_some() }
    /// The wheel; returns whether the rows moved.
    pub fn wheel(&mut self, r: Rect, up: i32, theme: &Theme) -> bool {
        let moved = self.scroll.wheel(0, up);
        self.look_under(r, theme);
        moved
    }
    /// The pointer over the scroll bar; returns whether that has it, and whether that shows.
    pub fn slide(&mut self, input: &InputState) -> (bool, bool) { (self.scroll.update(input), self.scroll.last_update_redraw()) }
    /// Each row's place in `r` as it is scrolled, in logical units.
    fn places(&self, r: Rect, theme: &Theme) -> Vec<Rect> { self.places_in(self.within(r), theme) }
    /// Where the rows go in `r`: beside the bar, if there is one, and from above the edge once they are scrolled.
    fn within(&self, r: Rect) -> Rect {
        let bar = if self.scroll.can_scroll() { ScrollBar::DEFAULT_WIDTH } else { 0 };
        Rect::new(r.x, r.y - self.scroll.offset().1, r.w - bar, r.h)
    }
    /// The rows under one another from the top of `r`.
    fn places_in(&self, r: Rect, theme: &Theme) -> Vec<Rect> {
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
        if !r.contains(x, y) { return None; }
        self.rows.iter().zip(self.places(r, theme)).find(|(_, at)| at.contains(x, y)).and_then(|(row, _)| match row.item { Item::Drawing { place, .. } => Some(place), _ => None })
    }
    /// The pointer is there, or left; returns whether that shows.
    pub fn hover(&mut self, r: Rect, at: Option<(i32, i32)>, theme: &Theme) -> bool {
        let before = self.over;
        self.pointer = at;
        self.look_under(r, theme);
        before != self.over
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
        self.scroll.draw_with(fb, theme, |fb| self.draw_rows(fb, r, theme));
    }
    fn draw_rows(&self, fb: &mut Surface, r: Rect, theme: &Theme) {
        let (back, within) = (theme.sidebar.back, self.within(r));
        for (row, at) in self.rows.iter().zip(self.places(r, theme)) {
            if at.bottom() <= r.y { continue; }
            if at.y >= r.bottom() { break; }
            let x = at.x + theme.space.m;
            let put = |fb: &mut Surface, words: &str, x: i32, at: &Rect, right: i32, size: f32, color: Color| {
                let words = text::fit(words, right - x, size, theme);
                text::draw_label_at(fb, words.as_bytes(), x, at, size, color, theme);
            };
            match &row.item {
                Item::Member => put(fb, &row.text, x, &at, at.right(), theme.text.caption, theme.text_secondary),
                Item::Away => put(fb, &row.text, x, &at, at.right(), theme.text.caption, mix(back, theme.text_secondary, 190)),
                Item::Note => for (i, line) in lines(&row.text, within, theme).iter().enumerate() {
                    put(fb, line, x, &Rect::new(at.x, at.y + i as i32 * LINE, at.w, LINE), at.right(), theme.text.small, theme.text_secondary);
                },
                Item::Drawing { place, faces, shown } => {
                    let ground = if *shown { theme.selected_soft } else if self.over == Some(*place) { mix(back, theme.text_primary, 16) } else { back };
                    if ground != back { drawing::rounded_rect(fb, at.x, at.y, at.w, at.h, theme.radius, ground); }
                    icons::draw(fb, Icon::Image, x, at.y + (at.h - ICON) / 2, ICON, &Palette::of(theme));
                    let faces = &faces[..faces.len().min(FACES)];
                    let step = FACE + BESIDE;
                    let first = at.right() - theme.space.s - if faces.is_empty() { 0 } else { FACE + (faces.len() as i32 - 1) * step };
                    put(fb, &row.text, x + ICON + theme.space.m, &at, first - theme.space.s, theme.text.body, theme.text_primary);
                    for (i, face) in faces.iter().enumerate() {
                        avatar(fb, Rect::new(first + i as i32 * step, at.y + (at.h - FACE) / 2, FACE, FACE), face, theme);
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
        nodes.extend(self.scroll.bar_nodes("sidebar", r, theme));
        nodes
    }
}
/// A note's lines, in the sidebar's width.
fn lines(note: &str, r: Rect, theme: &Theme) -> Vec<String> { text::wrap(note, r.w - 2 * (theme.space.s + theme.space.m), theme.text.small, theme) }
/// A disc in the member's color with the first letter of the name.
fn avatar(fb: &mut Surface, at: Rect, face: &Face, theme: &Theme) {
    let s = fb.ui_scale() as i32;
    libgfx::smooth::disc(fb, at.x * s, at.y * s, at.w * s, Color::rgb(face.color[0], face.color[1], face.color[2]));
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
        let rows = vec![Row::new(Item::Member, "Alex"), drawing((0, 1), "fish.gus"), Row::new(Item::Member, "Sam"), drawing((1, 1), "Untitled"), Row::new(Item::Away, "Kim is away"),
            Row::new(Item::Member, "Pat"), Row::new(Item::Note, "Pat has a newer Gus Kit. Update this one to see the drawings.")];
        assert!(sidebar.show(rows.clone(), r, theme) && !sidebar.show(rows, r, theme) && !sidebar.scroll.can_scroll());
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
    /// A full group in a low window: the wheel and the bar bring each drawing under the pointer, and none shows or takes a
    /// click outside the sidebar.
    #[test]
    fn more_members_than_there_is_room_for_scroll() {
        let (theme, r) = (&Theme::current(), Rect::new(0, 24, 196, 576));
        let mut sidebar = Sidebar::default();
        let rows: Vec<Row> = (0..16).flat_map(|i| [Row::new(Item::Member, format!("Member {i}")), Row::new(Item::Drawing { place: (i, 1), faces: Vec::new(), shown: false }, "Untitled")]).collect();
        sidebar.show(rows.clone(), r, theme);
        let (last, inside) = ((15, 1), |sidebar: &Sidebar| sidebar.places(r, theme)[31]);
        assert!(sidebar.scroll.can_scroll() && inside(&sidebar).y > r.bottom());
        // Beside the bar, and not under it.
        assert!(sidebar.places(r, theme).iter().all(|at| at.right() <= sidebar.scroll.view().right()));
        assert!(!sidebar.hover(r, Some((50, 25)), theme) && sidebar.is_under());
        while sidebar.wheel(r, -1, theme) {}
        let at = inside(&sidebar);
        assert!(at.y > r.y && at.bottom() <= r.bottom());
        sidebar.press(r, (at.x + 5, at.y + 5), theme);
        assert_eq!(sidebar.release(r, (at.x + 5, at.y + 5), theme), Some(last));
        // The row that the wheel brought under the pointer is the one that lights up.
        sidebar.hover(r, Some((at.x + 5, at.y + 5)), theme);
        assert_eq!(sidebar.over, Some(last));
        assert!(sidebar.wheel(r, 1, theme) && sidebar.over != Some(last));
        // What is scrolled off lies over the menu bar, and is not there for a press.
        while sidebar.wheel(r, -1, theme) {}
        assert!(sidebar.at(r, at.x + 5, 10, theme).is_none());
        let nodes = sidebar.nodes(r, theme);
        assert!(nodes.iter().any(|n| n.key == "sidebar/scroll") && nodes.iter().find(|n| n.key == "drawing-0-1").is_some_and(|n| n.clip[3] == 0));
        // The drawing that comes to the front is in view, and who looks at it moves nothing.
        let front = |i: usize, faces: Vec<Face>| { let mut rows = rows.clone(); rows[i].item = Item::Drawing { place: (i / 2, 1), faces, shown: true }; rows };
        sidebar.show(front(1, Vec::new()), r, theme);
        let places = sidebar.places(r, theme);
        assert!(places[0].y >= r.y && places[0].y < places[1].y && places[1].bottom() <= r.bottom());
        sidebar.wheel(r, -5, theme);
        let down = sidebar.scroll.offset();
        sidebar.show(front(1, vec![Face { name: "Sam".into(), color: [0; 3] }]), r, theme);
        assert_eq!(sidebar.scroll.offset(), down);
        sidebar.show(front(31, Vec::new()), r, theme);
        assert!(inside(&sidebar).y > r.y && inside(&sidebar).bottom() <= r.bottom());
        // A drag of the thumb goes back to the first, and rows that fit leave nothing scrolled.
        let bar = r.right() - 5;
        for (x, y, now, before) in [(bar, r.bottom() - 10, 1, 0), (bar, r.y - 500, 1, 1), (bar, r.y - 500, 0, 1)] { assert!(sidebar.slide(&InputState::from_raw(x, y, now, before, 0)).0); }
        assert_eq!(sidebar.scroll.offset(), (0, 0));
        sidebar.wheel(r, -5, theme);
        sidebar.show(rows[..4].to_vec(), r, theme);
        assert!(!sidebar.scroll.can_scroll() && sidebar.scroll.offset() == (0, 0));
    }
}
