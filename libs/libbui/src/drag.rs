//! Drag and drop inside one window.
//!
//! # Interface
//!
//! ```text
//! let mut drag = Drag::<Payload>::default();
//! drag.arm(at, payload)                       // on a press over a draggable item
//! drag.update(&input, window) -> DragEvent<T> // each pointer event, with the window's rect
//!     None | Started | Moved(at) | Dropped { payload, at } | Cancelled
//! drag.cancel() -> DragEvent<T>               // on Escape or Event::PointerCancel
//! drag.is_dragging(); drag.at(); drag.payload()
//! drag.edge_scroll(view) -> i32               // a scroll step while the pointer is near view's top or bottom
//! draw_drag_label(fb, at, &DragLabel { name, count, copying }, theme) // the floating label by the pointer
//! draw_drop_target(fb, rect, theme)           // the accent outline on the target under it
//! drag_label_node(key, parent, at, &label, surface, theme) // the label as a `status` node
//! // claim-lint:ok: these are the variants' names; libs/libbui/tests/drag.rs checks the events.
//! ```
//!
//! A drag starts once the pointer has moved `THRESHOLD` logical units from the press, so a
//! click stays a click: a release before that gives `None` and the app treats it as a click.
//! A release inside the window drops; a release outside it cancels. bwm keeps sending moves to
//! the window the press began in, even outside it, so `window` (`Rect::new(0, 0, w, h)` in
//! the window's logical units) is how a release outside is known. `Cancelled` and `Dropped`
//! each come once; after either the drag is idle until the next `arm`. claim-lint:ok:
//! libs/libbui/tests/drag.rs checks the click, Escape, and the release outside.
//!
//! The app decides what accepts a drop, whether it is a copy (for example while Option is
//! held), and how the target reports itself (its node's `hovered` flag). Moves between windows
//! are a later protocol change and not here.

use alloc::{format, string::String};
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::InputState;
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::progress::fit;

/// How far, in logical units, the pointer moves before a press becomes a drag.
pub const THRESHOLD: i32 = 4;
/// The band at a view's top and bottom where a held drag scrolls it.
pub const EDGE: i32 = 24;
/// The largest scroll step `edge_scroll` gives, at the view's very edge or past it.
pub const EDGE_STEP: i32 = 16;
/// The widest a drag label's text is shown.
pub const LABEL_MAX: i32 = 220;

#[derive(Clone, Debug, PartialEq)]
pub enum DragEvent<T> {
    None,
    /// The pointer moved far enough: the drag is under way.
    Started,
    /// The pointer moved during the drag; `at` is where it is now.
    Moved((i32, i32)),
    /// Released inside the window: the app applies the drop at `at`.
    Dropped { payload: T, at: (i32, i32) },
    /// Released outside the window, or cancelled: the app leaves its items as they were.
    Cancelled,
}

#[derive(Default)]
enum State<T> {
    #[default]
    Idle,
    Armed { origin: (i32, i32), payload: T },
    Dragging { at: (i32, i32), payload: T },
}

pub struct Drag<T> {
    state: State<T>,
}

impl<T> Default for Drag<T> {
    fn default() -> Self { Self { state: State::Idle } }
}

impl<T> Drag<T> {
    /// Ready a drag of `payload` from a press at `at`. It starts only after `THRESHOLD` units
    /// of movement with the button held.
    pub fn arm(&mut self, at: (i32, i32), payload: T) {
        self.state = State::Armed { origin: at, payload };
    }

    pub fn is_dragging(&self) -> bool { matches!(self.state, State::Dragging { .. }) }
    pub fn is_armed(&self) -> bool { matches!(self.state, State::Armed { .. }) }
    /// The pointer while dragging.
    pub fn at(&self) -> Option<(i32, i32)> {
        match self.state { State::Dragging { at, .. } => Some(at), _ => None }
    }
    pub fn payload(&self) -> Option<&T> {
        match &self.state { State::Armed { payload, .. } | State::Dragging { payload, .. } => Some(payload), State::Idle => None }
    }

    /// Drop the drag without applying it: `Cancelled` if one was under way; an armed press is
    /// forgotten and reports no event.
    pub fn cancel(&mut self) -> DragEvent<T> {
        match core::mem::take(&mut self.state) {
            State::Dragging { .. } => DragEvent::Cancelled,
            _ => DragEvent::None,
        }
    }

    pub fn update(&mut self, input: &InputState, window: Rect) -> DragEvent<T> {
        let at = (input.mouse_x, input.mouse_y);
        let released = input.mouse_released || !input.mouse_down;
        match core::mem::take(&mut self.state) {
            State::Idle => DragEvent::None,
            State::Armed { origin, payload } => {
                if released { return DragEvent::None; }
                let (dx, dy) = (i64::from(at.0 - origin.0), i64::from(at.1 - origin.1));
                if dx * dx + dy * dy >= i64::from(THRESHOLD * THRESHOLD) {
                    self.state = State::Dragging { at, payload };
                    DragEvent::Started
                } else {
                    self.state = State::Armed { origin, payload };
                    DragEvent::None
                }
            }
            State::Dragging { at: was, payload } => {
                if released {
                    // A release with no position of its own (the button simply up) is where the
                    // pointer last was.
                    let at = if input.mouse_released { at } else { was };
                    return if window.contains(at.0, at.1) { DragEvent::Dropped { payload, at } } else { DragEvent::Cancelled };
                }
                self.state = State::Dragging { at, payload };
                if at == was { DragEvent::None } else { DragEvent::Moved(at) }
            }
        }
    }

    /// The scroll step for `view` while dragging: negative near its top (scroll up), positive
    /// near its bottom, growing to `EDGE_STEP` at the edge and beyond it; 0 elsewhere, when the
    /// pointer is beside the view, or when no drag is under way.
    pub fn edge_scroll(&self, view: Rect) -> i32 {
        let Some((x, y)) = self.at() else { return 0 };
        if x < view.x || x >= view.right() || view.h <= 0 { return 0; }
        let band = EDGE.min(view.h / 2).max(1);
        let step = |depth: i32| ((depth.min(band) * EDGE_STEP + band - 1) / band).max(1);
        if y < view.y + band {
            -step(view.y + band - y)
        } else if y >= view.bottom() - band {
            step(y - (view.bottom() - band) + 1)
        } else {
            0
        }
    }
}

/// What a drag's floating label says: the one item's `name`, or "`count` items" when `count`
/// is more than one, with a plus mark when the drop will copy.
#[derive(Clone, Copy, Debug)]
pub struct DragLabel<'a> {
    pub name: &'a str,
    pub count: usize,
    pub copying: bool,
}

impl DragLabel<'_> {
    /// The label's text, before it is shortened to fit.
    pub fn text(&self) -> String {
        if self.count > 1 { format!("{} items", self.count) } else { String::from(self.name) }
    }
    fn fitted(&self, theme: &Theme) -> String {
        String::from(fit(&self.text(), LABEL_MAX, label_size(theme), theme))
    }
}

fn label_size(theme: &Theme) -> f32 { theme.text.small }

/// Where the label for a pointer at `at` lies, kept inside the surface.
fn label_rect(fb_w: i32, fb_h: i32, at: (i32, i32), text_w: i32, copying: bool, theme: &Theme) -> Rect {
    let h = text::text_height(theme) + 2 * theme.space.s + 2;
    let badge = if copying { h - 4 + theme.space.s } else { 0 };
    let w = text_w + 2 * theme.space.m + badge;
    // Below and right of the pointer's tip, so the target under the tip stays visible.
    let (mut x, mut y) = (at.0 + 12, at.1 + 10);
    if x + w > fb_w { x = (at.0 - 12 - w).max(0); }
    if y + h > fb_h { y = (at.1 - 10 - h).max(0); }
    Rect::new(x, y, w, h)
}

/// Draw a drag's floating label beside the pointer at `at`.
pub fn draw_drag_label(fb: &mut FrameBuf, at: (i32, i32), label: &DragLabel<'_>, theme: &Theme) {
    let s = fb.ui_scale().max(1) as i32;
    let line = label.fitted(theme);
    let size = label_size(theme);
    let tw = text::text_width_at(line.as_bytes(), size, theme);
    let r = label_rect(fb.width() as i32 / s, fb.height() as i32 / s, at, tw, label.copying, theme);
    let radius = r.h / 2;
    // A soft shadow one unit down, a hairline edge, then the fill.
    shapes::rounded_rect(fb, r.x, r.y + 1, r.w, r.h, radius, theme.group.shadow);
    shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, theme.border);
    shapes::rounded_rect(fb, r.x + 1, r.y + 1, r.w - 2, r.h - 2, radius - 1, theme.widget_bg_active);
    let mut x = r.x + theme.space.m;
    if label.copying {
        // A filled accent disc with a plus: the drop copies.
        let d = r.h - 4;
        let (cx, cy) = (r.x + 2, r.y + 2);
        shapes::rounded_rect(fb, cx, cy, d, d, d / 2, theme.accent);
        let (mid_x, mid_y, arm) = (cx + d / 2, cy + d / 2, d / 4);
        shapes::fill_rect(fb, mid_x - arm, mid_y - 1, 2 * arm + 1, 2, theme.text_active);
        shapes::fill_rect(fb, mid_x - 1, mid_y - arm, 2, 2 * arm + 1, theme.text_active);
        x = cx + d + theme.space.s;
    }
    let y = r.y + (r.h - text::text_height(theme)) / 2;
    text::draw_text_at(fb, line.as_bytes(), x, y + 1, size, theme.text_primary, theme);
}

/// Draw the accent outline that marks `rect` as the drop target. It covers only a 2-unit band
/// inside `rect`'s edge, so the target's own drawing shows through.
pub fn draw_drop_target(fb: &mut FrameBuf, rect: Rect, theme: &Theme) {
    let t = 2;
    if rect.w <= 2 * t || rect.h <= 2 * t {
        shapes::fill_rect(fb, rect.x, rect.y, rect.w, rect.h, theme.accent);
        return;
    }
    let radius = theme.radius.max(t);
    // The rounded rectangle, clipped to each of its four edge bands: rounded outside corners,
    // and the inside left untouched.
    for band in [
        Rect::new(rect.x, rect.y, rect.w, t),
        Rect::new(rect.x, rect.bottom() - t, rect.w, t),
        Rect::new(rect.x, rect.y + t, t, rect.h - 2 * t),
        Rect::new(rect.right() - t, rect.y + t, t, rect.h - 2 * t),
    ] {
        shapes::push_clip(fb, libgfx::surface::Rect::new(band.x, band.y, band.w, band.h));
        shapes::rounded_rect(fb, rect.x, rect.y, rect.w, rect.h, radius, theme.accent);
        fb.pop_clip();
    }
}

/// The drag label as a `status` node named by its text, at the bounds `draw_drag_label` uses on
/// a logical surface the size of `surface`.
pub fn drag_label_node(key: &str, parent: Option<&str>, at: (i32, i32), label: &DragLabel<'_>, surface: Rect, theme: &Theme) -> Node {
    let line = label.fitted(theme);
    let tw = text::text_width_at(line.as_bytes(), label_size(theme), theme);
    let r = label_rect(surface.w, surface.h, at, tw, label.copying, theme);
    let mut n = crate::widget::node(key, parent, Role::Status, &line, r, surface);
    n.value = serde_json::json!({"count": label.count, "copy": label.copying});
    crate::widget::flag(&mut n, Flag::Enabled, true);
    n
}
