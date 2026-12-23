//! Stable-id gesture calculations and owner-mediated resize requests.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Edge { Top, Bottom, Left, Right, TopLeft, TopRight, BottomLeft, BottomRight }

/// A title bar held down. The window follows the pointer at once, except on the second press of
/// a double-click, which stays one until the pointer has moved `slack` pixels.
pub(super) struct Drag { id: Option<u64>, offset: (i32, i32), slack: Option<((i32, i32), i32)> }
impl Drag {
    pub(super) fn new(id: u64, point: (i32, i32), origin: (i32, i32)) -> Self {
        Self { id: Some(id), offset: (point.0 - origin.0, point.1 - origin.1), slack: None }
    }
    pub(super) fn second(id: u64, point: (i32, i32), origin: (i32, i32), slack: i32) -> Self {
        Self { slack: Some((point, slack)), ..Self::new(id, point, origin) }
    }
    /// Whether its release now ends a double-click.
    pub(super) fn double_click(&self) -> bool { self.slack.is_some() }
    pub(super) fn id(&self) -> Option<u64> { self.id }
    pub(super) fn motion(&mut self, ids: &[u64], point: (i32, i32)) -> Option<(usize, (i32, i32))> {
        let index = ids.iter().position(|id| Some(*id) == self.id);
        if index.is_none() { self.id = None; }
        if let Some(((x, y), slack)) = self.slack {
            if (point.0 - x).abs() <= slack && (point.1 - y).abs() <= slack { return None; }
            self.slack = None;
        }
        index.map(|i| (i, (point.0 - self.offset.0, point.1 - self.offset.1)))
    }
}

/// Where dragged windows were and are since the last composed frame. A pointer reports motion
/// faster than frames are drawn, so the motions between two frames share one repaint.
#[derive(Default)]
pub(super) struct Moved { area: Option<(i32, i32, i32, i32)> }
impl Moved {
    /// A window with bounds `old` now has bounds `new`.
    pub(super) fn step(&mut self, old: (i32, i32, i32, i32), new: (i32, i32, i32, i32)) {
        let join = |a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3));
        self.area = Some(self.area.map_or(old, |area| join(area, old))).map(|area| join(area, new));
    }
    /// The area the next frame repaints, once.
    pub(super) fn take(&mut self) -> Option<(i32, i32, i32, i32)> { self.area.take() }
}

/// A title bar control held down. It acts when it is released over itself, unless the pointer has
/// left it since the press.
#[derive(Clone, Copy)]
pub(super) struct Press<C> { pub id: u64, pub control: C, dropped: bool }
impl<C: Copy + PartialEq> Press<C> {
    pub(super) fn new(id: u64, control: C) -> Self { Self { id, control, dropped: false } }
    /// The pointer moved, and is over control `at` of a window. Leaving this one drops the press
    /// for good, and the button stays this gesture's until it is released.
    pub(super) fn motion(&mut self, at: Option<(u64, C)>) { self.dropped |= !self.over(at); }
    /// Whether a release over control `at` of a window acts.
    pub(super) fn over(&self, at: Option<(u64, C)>) -> bool {
        !self.dropped && at == Some((self.id, self.control))
    }
}

pub(super) struct Resize { pub id: u64, edge: Edge, anchor: (i32, i32), pub origin: (i32, i32, usize, usize) }
impl Resize {
    pub(super) fn new(id: u64, edge: Edge, anchor: (i32, i32), origin: (i32, i32, usize, usize)) -> Self {
        Self { id, edge, anchor, origin }
    }
    pub(super) fn size(&self, point: (i32, i32), scale: u32, screen_w: usize, screen_h: usize) -> (u32, u32) {
        let (x, y, w, h) = self.origin;
        let (dx, dy) = (point.0 - self.anchor.0, point.1 - self.anchor.1);
        let mut width = w as i32;
        let mut height = h as i32;
        match self.edge {
            Edge::Right => width += dx, Edge::Left => width -= dx,
            Edge::Bottom => height += dy, Edge::Top => height -= dy,
            Edge::TopLeft => { width -= dx; height -= dy; },
            Edge::TopRight => { width += dx; height -= dy; },
            Edge::BottomLeft => { width -= dx; height += dy; },
            Edge::BottomRight => { width += dx; height += dy; },
        }
        // Left/top gestures keep the far edge fixed; right/bottom gestures
        // keep the origin fixed. An untouched axis keeps its current size,
        // including when a dragged window extends beyond the desktop.
        if matches!(self.edge, Edge::Left | Edge::TopLeft | Edge::BottomLeft) {
            width = width.min(x + w as i32).max((120 * scale) as i32);
        } else if matches!(self.edge, Edge::Right | Edge::TopRight | Edge::BottomRight) {
            width = width.min(screen_w as i32 - x.max(0)).max((120 * scale) as i32);
        }
        // The frame stays between the bars, and the client gets the frame less its chrome.
        let look = super::look::active();
        let px = |units: usize| (units as u32 * scale) as i32;
        if matches!(self.edge, Edge::Top | Edge::TopLeft | Edge::TopRight) {
            height = height.min(y + h as i32 - px(look.taskbar_height)).max((116 * scale) as i32);
        } else if matches!(self.edge, Edge::Bottom | Edge::BottomLeft | Edge::BottomRight) {
            height = height.min(screen_h as i32 - px(look.appbar_height) - y).max((116 * scale) as i32);
        }
        ((width - px(2 * look.border_width)).clamp(1, 4096) as u32,
         (height - px(look.title_bar_height + 2 * look.border_width)).clamp(1, 4096) as u32)
    }
}

#[derive(Default)]
pub(super) struct ResizeQueue { pending: Option<(u32, u32)>, desired: Option<(u32, u32)> }
impl ResizeQueue {
    /// Coalescing lasts for one gesture. Owners may refuse without a LIST
    /// size change, so a new press must not inherit an unanswered request.
    pub(super) fn begin(&mut self) { *self = Self::default(); }
    pub(super) fn motion(&mut self, current: (u32, u32), candidate: (u32, u32)) -> Option<(u32, u32)> {
        if let Some(pending) = self.pending {
            self.desired = (candidate != pending).then_some(candidate);
            return None;
        }
        if candidate == current { self.desired = None; return None; }
        self.pending = Some(candidate);
        Some(candidate)
    }
    pub(super) fn observed(&mut self, old: (u32, u32), current: (u32, u32)) -> Option<(u32, u32)> {
        if old == current { return None; }
        self.pending = None;
        self.desired.take().filter(|size| *size != current).inspect(|size| self.pending = Some(*size))
    }
}
