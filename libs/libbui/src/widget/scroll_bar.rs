//! Scroll bar: how far content larger than its view is scrolled, down or across.
//!
//! The thumb is as long as the part of the content in view and can be dragged. A press on the
//! track scrolls a page toward the pointer, and goes on while it is held: the app asks
//! [`ScrollBar::wake`] when to call [`ScrollBar::tick`]. [`super::scroll_view::ScrollView`]
//! keeps two bars beside a view and is what most apps want.

use libgfx::surface::Surface as FrameBuf;

use super::file_browser::icons::mix;
use super::rows::fill_round;
use crate::drawing as shapes;
use crate::input::InputState;
use crate::rect::Rect;
use crate::theme::Theme;

/// The track's width, and the thumb's at rest; under the pointer the thumb fills the track.
const TRACK_W: i32 = 8;
const THUMB_W: i32 = 6;
const MIN_THUMB: i32 = 20;
/// A held press on the track scrolls again after this long, and then this often.
const HOLD_MS: u64 = 400;
const REPEAT_MS: u64 = 60;

/// A press held on the track.
#[derive(Clone, Copy, Debug)]
struct Hold {
    /// Where the pointer is along the bar, and whether the press was past the thumb.
    at: i32,
    forward: bool,
    due_ms: u64,
    /// Whether `wake` has told the app of `due_ms`.
    told: bool,
}

/// A scroll bar for content longer than the view.
///
/// ```
#[doc = concat!("use ", env!("CARGO_CRATE_NAME"), "::{InputState, Rect, widget::scroll_bar::ScrollBar};")]
///
/// let (win_w, win_h) = (320, 240);
/// let (content_height, visible_height) = (600, win_h);
/// let mut bar = ScrollBar::new(
///     Rect::new(win_w - ScrollBar::DEFAULT_WIDTH, 0, ScrollBar::DEFAULT_WIDTH, win_h),
///     content_height,
///     visible_height,
/// );
///
/// // Forward a scroll event's delta, then update mouse input.
/// bar.scroll(-2);
/// assert_eq!(bar.offset(), 80);
/// let input = InputState::from_raw(0, 0, 0, 0, 0);
/// bar.update(&input);
///
/// ```
#[derive(Clone, Copy, Debug)]
pub struct ScrollBar {
    rect: Rect,
    /// Whether it lies along the bottom and scrolls across.
    across: bool,
    /// The lengths of the content and of the part in view, and the units scrolled past.
    content: i32,
    view: i32,
    offset: i32,
    /// Where a drag of the thumb began, along the bar, and the offset then.
    grab: Option<(i32, i32)>,
    hold: Option<Hold>,
    /// The pointer, unless a button was pressed elsewhere.
    pointer: Option<(i32, i32)>,
    hovered: bool,
    now_ms: u64,
    enabled: bool,
    redraw: bool,
}

impl ScrollBar {
    /// The room a bar takes beside the content.
    pub const DEFAULT_WIDTH: i32 = 12;
    /// How far one step of the wheel or an arrow key scrolls.
    pub const STEP: i32 = 40;

    /// A bar in `rect`, down the right side of content `content` units high in a view `view`
    /// units high.
    pub fn new(rect: Rect, content: i32, view: i32) -> Self {
        Self {
            rect, across: false, content, view, offset: 0, grab: None, hold: None, pointer: None,
            hovered: false, now_ms: 0, enabled: true, redraw: false,
        }
    }

    /// A bar in `rect`, along the bottom of content `content` units wide in a view `view`
    /// units wide.
    pub fn horizontal(rect: Rect, content: i32, view: i32) -> Self {
        Self { across: true, ..Self::new(rect, content, view) }
    }

    /// The units scrolled past the content's start.
    pub fn offset(&self) -> i32 {
        self.offset
    }

    /// The new lengths of the content and the view; the offset stays, or goes to the new end.
    pub fn set_dimensions(&mut self, content: i32, view: i32) {
        if (self.content, self.view) != (content, view) {
            (self.content, self.view) = (content, view);
            self.offset = self.offset.clamp(0, self.max_scroll());
            self.moved();
        }
    }

    pub fn set_rect(&mut self, rect: Rect) {
        if self.rect != rect {
            self.rect = rect;
            self.moved();
        }
    }

    /// Scroll to `offset`, or as near as the content reaches. Returns whether it moved.
    pub fn set_offset(&mut self, offset: i32) -> bool {
        self.scroll_to(offset.into())
    }

    fn scroll_to(&mut self, to: i64) -> bool {
        let to = to.clamp(0, self.max_scroll().into()) as i32;
        let moved = to != self.offset;
        self.offset = to;
        if moved {
            self.moved();
        }
        moved
    }

    /// The thumb moved: publish it, and see whether it is now under a still pointer.
    fn moved(&mut self) {
        crate::layout::layout_changed();
        self.hovered = self.enabled && self.can_scroll()
            && self.pointer.is_some_and(|(x, y)| self.thumb_rect().contains(x, y));
    }

    /// The wheel: positive `steps` scroll toward the start, 40 units each.
    pub fn scroll(&mut self, steps: i32) {
        self.redraw = self.enabled
            && self.scroll_to(i64::from(self.offset) - i64::from(steps) * i64::from(Self::STEP));
    }

    /// Scroll a view's length on, or back, keeping one step of it in sight.
    pub fn page(&mut self, forward: bool) -> bool {
        let page = i64::from((self.view - Self::STEP).max(self.view / 2).max(1));
        self.scroll_to(i64::from(self.offset) + if forward { page } else { -page })
    }

    /// Whether the most recent input changed the scrollbar's drawing.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            (self.grab, self.hold, self.hovered) = (None, None, false);
        }
    }

    /// Whether the bar has a press: the thumb is dragged, or the track held.
    pub fn held(&self) -> bool {
        self.grab.is_some() || self.hold.is_some()
    }

    /// Process mouse input. Returns true when consumed; callers should not pass it to widgets
    /// behind the bar.
    pub fn update(&mut self, input: &InputState) -> bool {
        self.redraw = false;
        if !self.enabled {
            return false;
        }
        self.now_ms = input.time_ms;
        let before = (self.offset, self.grab.is_some(), self.hovered);
        let consumed = self.update_inner(input);
        let elsewhere = input.mouse_down && !self.held();
        self.pointer = (!elsewhere).then_some((input.mouse_x, input.mouse_y));
        self.hovered = self.can_scroll()
            && self.pointer.is_some_and(|(x, y)| self.thumb_rect().contains(x, y));
        self.redraw = before != (self.offset, self.grab.is_some(), self.hovered);
        consumed
    }

    fn update_inner(&mut self, input: &InputState) -> bool {
        let (x, y) = (input.mouse_x, input.mouse_y);
        let at = if self.across { x } else { y };
        if !self.can_scroll() || !input.mouse_down {
            // The release of a press that the bar had is the bar's too.
            let had = self.held();
            (self.grab, self.hold) = (None, None);
            return had;
        }
        if input.mouse_pressed {
            (self.grab, self.hold) = (None, None);
            if !self.rect.contains(x, y) {
                return false;
            }
            if self.thumb_rect().contains(x, y) {
                self.grab = Some((at, self.offset));
            } else {
                let forward = at >= self.thumb().0;
                self.hold = Some(Hold { at, forward, due_ms: input.time_ms.saturating_add(HOLD_MS), told: false });
                self.page(forward);
            }
            return true;
        }
        if let Some((from, offset)) = self.grab {
            let room = i64::from((self.span().1 - self.thumb().1).max(1));
            let by = i64::from(at) - i64::from(from);
            self.scroll_to(i64::from(offset) + by * i64::from(self.max_scroll()) / room);
        }
        if let Some(hold) = &mut self.hold {
            hold.at = at;
        }
        self.held()
    }

    /// While the track is held, how many milliseconds after the last input or tick to call
    /// `tick`. A wait is given once, so an app can ask after each event.
    pub fn wake(&mut self) -> Option<u64> {
        let now = self.now_ms;
        let hold = self.hold.as_mut().filter(|hold| !hold.told)?;
        hold.told = true;
        Some(hold.due_ms.saturating_sub(now))
    }

    /// Time passed: scroll on toward a press held on the track, until the thumb is under it.
    /// Returns whether the bar moved.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        self.now_ms = now_ms;
        let (from, length) = self.thumb();
        let Some(hold) = self.hold.as_mut().filter(|hold| now_ms >= hold.due_ms) else { return false };
        (hold.due_ms, hold.told) = (now_ms.saturating_add(REPEAT_MS), false);
        let forward = hold.forward;
        let beyond = if forward { hold.at >= from + length } else { hold.at < from };
        beyond && self.page(forward)
    }

    /// Draw the track and the thumb, unless the content fits in the view.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        if !self.can_scroll() {
            return;
        }
        let (r, thumb) = (self.rect, self.thumb_rect());
        let live = self.grab.is_some() || self.hovered;
        let color = if live { theme.scroll_thumb_active } else { theme.scroll_thumb };
        if theme.radius <= 0 {
            // A look with square corners fills the whole track, and insets the thumb in it.
            shapes::fill_rect(fb, r.x, r.y, r.w, r.h, theme.scroll_track);
            let (dx, dy) = if self.across { (1, 2) } else { (2, 1) };
            shapes::fill_rect(fb, thumb.x + dx, thumb.y + dy, (thumb.w - 2 * dx).max(2), (thumb.h - 2 * dy).max(2), color);
            return;
        }
        let track = self.lane(r, TRACK_W, 2);
        fill_round(fb, track, track.w.min(track.h) / 2, theme.scroll_track);
        let (width, ends) = if live { (TRACK_W, 2) } else { (THUMB_W, 3) };
        let thumb = self.lane(thumb, width, ends);
        let color = if self.enabled { color } else { mix(theme.scroll_thumb, theme.scroll_track, 140) };
        fill_round(fb, thumb, thumb.w.min(thumb.h) / 2, color);
    }

    /// `r`, a part of the bar, narrowed to `width` in its middle and by `ends` at each end.
    fn lane(&self, r: Rect, width: i32, ends: i32) -> Rect {
        if self.across {
            let h = width.min(r.h);
            Rect::new(r.x + ends, r.y + (r.h - h) / 2, (r.w - 2 * ends).max(0), h)
        } else {
            let w = width.min(r.w);
            Rect::new(r.x + (r.w - w) / 2, r.y + ends, w, (r.h - 2 * ends).max(0))
        }
    }

    /// Whether there is more content than the view shows.
    pub fn can_scroll(&self) -> bool {
        self.content > self.view
    }

    /// The offset at the content's end.
    pub fn max_scroll(&self) -> i32 {
        self.content.saturating_sub(self.view).max(0)
    }

    /// The bar's start and length, along it.
    fn span(&self) -> (i32, i32) {
        if self.across { (self.rect.x, self.rect.w) } else { (self.rect.y, self.rect.h) }
    }

    /// The thumb's start and length, along the bar: as much of the bar as the view shows of
    /// the content, but long enough to press.
    fn thumb(&self) -> (i32, i32) {
        let (start, length) = self.span();
        let max = i64::from(self.max_scroll());
        if max == 0 {
            return (start, length);
        }
        let shown = i64::from(length) * i64::from(self.view) / i64::from(self.content);
        let thumb = (shown as i32).max(MIN_THUMB).min(length);
        let room = i64::from(length - thumb);
        (start + (room * i64::from(self.offset) / max) as i32, thumb)
    }

    fn thumb_rect(&self) -> Rect {
        let ((at, length), r) = (self.thumb(), self.rect);
        if self.across { Rect::new(at, r.y, length, r.h) } else { Rect::new(r.x, at, r.w, length) }
    }
}

impl super::Widget for ScrollBar {
    type Event = bool;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { ScrollBar::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { ScrollBar::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Scrollbar, "", self.rect, clip);
        n.value = self.offset.into();
        super::flag(&mut n, crate::tree::Flag::Enabled, self.enabled);
        super::flag(&mut n, crate::tree::Flag::Pressed, self.held());
        let visible = self.can_scroll() && n.clip[2] > 0 && n.clip[3] > 0;
        super::flag(&mut n, crate::tree::Flag::Visible, visible);
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> alloc::vec::Vec<crate::tree::Node> {
        use crate::tree::{Flag, Role};
        let track = self.tree_node(key, parent, clip);
        let mut thumb = super::node(&alloc::format!("{key}/thumb"), Some(key), Role::ScrollThumb,
            "", self.thumb_rect(), self.rect.intersection(clip));
        super::flag(&mut thumb, Flag::Enabled, self.enabled);
        super::flag(&mut thumb, Flag::Pressed, self.grab.is_some());
        super::flag(&mut thumb, Flag::Hovered, self.hovered);
        let visible = self.can_scroll() && thumb.clip[2] > 0 && thumb.clip[3] > 0;
        super::flag(&mut thumb, Flag::Visible, visible);
        alloc::vec![track, thumb]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Tree;
    use crate::widget::Widget;

    #[test]
    fn published_thumb_is_the_drawing_thumb() {
        let theme = Theme::current();
        for height in [12, 80, 173] {
            let mut bar = ScrollBar::new(Rect::new(10, 20, 12, height), 800, 160);
            for delta in [0, -3, -100, 2] {
                bar.scroll(delta);
                let nodes = bar.tree_nodes("scroll", Some("root"), Rect::new(0, 0, 500, 500), &theme);
                assert_eq!(nodes.len(), 2, "track must publish its drawing thumb");
                assert_eq!(nodes[1].key, "scroll/thumb");
                assert_eq!(nodes[1].parent.as_deref(), Some("scroll"));
                assert_eq!(nodes[1].bounds, bar.thumb_rect().as_tree_rect());
                let tree = Tree { root: nodes[0].clone(), children: nodes[1..].to_vec() };
                let mut page = [0; 4096];
                tree.write(&mut page).unwrap();
                assert_eq!(Tree::parse(&page).unwrap(), tree);
            }
        }
    }
}
