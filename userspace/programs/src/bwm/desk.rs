use super::*;

// ─── Window Defaults (Position/Size Memory) ─────────────────────────────────

pub(super) struct WindowDefaults {
    /// The title its window opened with, padded with zeros.
    pub(super) title: [u8; 64],
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) valid: bool,
}

pub(super) fn save_window_defaults(win: &Window, defaults: &mut [WindowDefaults; MAX_DEFAULTS]) {
    let mut slot = None;
    for i in 0..MAX_DEFAULTS {
        if defaults[i].valid && defaults[i].title == win.opened_as {
            slot = Some(i);
            break;
        }
    }
    if slot.is_none() {
        for i in 0..MAX_DEFAULTS {
            if !defaults[i].valid {
                slot = Some(i);
                break;
            }
        }
    }
    if let Some(i) = slot {
        // A window at full size opens again where it was before.
        let (x, y) = win.back.map_or((win.x, win.y), |back| (back.x, back.y));
        defaults[i].title = win.opened_as;
        defaults[i].x = x;
        defaults[i].y = y;
        defaults[i].width = win.width;
        defaults[i].height = win.height;
        defaults[i].valid = true;
    }
}

pub(super) fn find_window_defaults(
    title: &[u8; 64], defaults: &[WindowDefaults; MAX_DEFAULTS],
) -> Option<(i32, i32, usize, usize)> {
    for d in defaults.iter() {
        if d.valid && d.title == *title {
            return Some((d.x, d.y, d.width, d.height));
        }
    }
    None
}

// ─── Window ─────────────────────────────────────────────────────────────────

pub(super) struct Window {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: usize,
    pub(super) height: usize,
    /// What the app calls it now, padded with zeros.
    pub(super) title: [u8; 64],
    pub(super) title_len: usize,
    /// The title it opened with, by which its place is remembered.
    pub(super) opened_as: [u8; 64],
    pub(super) window_id: u64,
    pub(super) owner_pid: u32,
    /// The first composed frame showing this client has been checked.
    pub(super) frame_checked: bool,
    /// Delay resize validation until input and the owner have settled.
    pub(super) check_after_ms: u64,
    /// Fixed far edges for owner-mediated left/top resizes.
    pub(super) resize_queue: gesture::ResizeQueue,
    pub(super) resize_right: Option<i32>,
    pub(super) resize_bottom: Option<i32>,
    /// Where a window at full size goes back to.
    pub(super) back: Option<Place>,
    /// Where it goes, and what `back` becomes, once its app takes the size it was asked for.
    pub(super) moving: Option<(Place, Option<Place>)>,
    /// bwm's own questions and errors keep their size, and have no control for it.
    pub(super) fixed: bool,
    /// Composed frames whose check found this client had committed again since the frame
    /// sampled it.
    pub(super) check_moved: u32,
    /// Stable ordering for appbar (assigned at discovery time)
    pub(super) creation_order: u32,
    /// Chromeless windows have no title bar, border, or chrome buttons.
    /// Detected by title prefix \x01.
    pub(super) chromeless: bool,
    pub(super) published_stack: Option<(u32, bool, bool)>,
    /// The control the pointer is over, and whether it is held down there.
    pub(super) hovered: Option<Control>,
    pub(super) held: bool,
}

/// A window's frame origin and its content's size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place { pub(super) x: i32, pub(super) y: i32, pub(super) size: (u32, u32) }

/// A button in a window's title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control { Minimize, Maximize, Close }

/// What a window has at a point.
pub(super) enum Part { Edge(ResizeEdge), Control(Control), Title, Body }

/// The topmost window at a point between the bars, and its part there.
pub(super) fn part_at(windows: &[Window], stack: &Stack, x: i32, y: i32) -> Option<(usize, Part)> {
    let work = ui().layout.work;
    if y < work.y || y >= work.y + work.height as i32 || menu::covers(x, y) { return None; }
    stack.order().iter().rev().filter(|id| !stack.minimized(**id)).find_map(|id| {
        let i = windows.iter().position(|w| w.window_id == *id)?;
        let win = &windows[i];
        let part = if let Some(control) = win.control_at(x, y) { Part::Control(control) }
            // The edges reach slightly outside the frame.
            else if let Some(edge) = win.hit_resize_edge(x, y) { Part::Edge(edge) }
            else if win.hit_title(x, y) { Part::Title }
            else if win.hit_any(x, y) { Part::Body }
            else { return None };
        Some((i, part))
    })
}

/// The control at a point, with its window.
pub(super) fn control_over(windows: &[Window], stack: &Stack, x: i32, y: i32) -> Option<(u64, Control)> {
    match part_at(windows, stack, x, y)? {
        (i, Part::Control(control)) => Some((windows[i].window_id, control)),
        _ => None,
    }
}

/// Whether an app that was asked to go from one size to another and took `taken` did as asked: a
/// terminal stops at a whole row, but another change of size is the app's own.
fn answers(from: (u32, u32), asked: (u32, u32), taken: (u32, u32)) -> bool {
    let between = |a: u32, b: u32, n: u32| n >= a.min(b) && n <= a.max(b);
    between(from.0, asked.0, taken.0) && between(from.1, asked.1, taken.1)
}

impl Window {
    fn place(&self) -> Place {
        Place { x: self.x, y: self.y, size: (self.content_width() as u32, self.content_height() as u32) }
    }

    /// The place that fills the room between the bars. A window is at most 4,096 pixels a side.
    pub(super) fn full(&self) -> Place {
        let work = ui().layout.work;
        let size = |room: usize, chrome: usize| room.saturating_sub(chrome).clamp(1, 4096) as u32;
        Place { x: work.x, y: work.y, size: (size(work.width, self.width - self.content_width()),
            size(work.height, self.height - self.content_height())) }
    }

    /// Go to full size, or back from it. Returns the size to ask the app for: the window moves
    /// when the app takes it. A window that has that size already moves now.
    pub(super) fn toggle_full(&mut self) -> Option<(u32, u32)> {
        if self.fixed || self.chromeless { return None; }
        let now = self.place();
        let (to, back) = match self.back { Some(back) => (back, None), None => (self.full(), Some(now)) };
        self.resize_queue.begin();
        (self.resize_right, self.resize_bottom, self.moving) = (None, None, None);
        if to == now { return None; }
        if to.size == now.size {
            (self.x, self.y, self.back) = (to.x, to.y, back);
            return None;
        }
        self.moving = Some((to, back));
        Some(to.size)
    }

    /// The user gave the window a size: it is no longer at full size, or on its way.
    pub(super) fn sized_by_hand(&mut self) { (self.back, self.moving) = (None, None); }

    /// The controls from the title bar's right end.
    pub(super) fn controls(&self) -> &'static [Control] {
        if self.fixed { &[Control::Close, Control::Minimize] }
        else { &[Control::Close, Control::Maximize, Control::Minimize] }
    }

    pub(super) fn content_x(&self) -> i32 {
        if self.chromeless { self.x } else { self.x + px(look().border_width) as i32 }
    }
    pub(super) fn content_y(&self) -> i32 {
        if self.chromeless { self.y } else { self.y + px(look().title_bar_height) as i32 + px(look().border_width) as i32 }
    }
    pub(super) fn content_width(&self) -> usize {
        if self.chromeless { self.width } else { self.width.saturating_sub(px(look().border_width) * 2) }
    }
    pub(super) fn content_height(&self) -> usize {
        if self.chromeless { self.height } else { self.height.saturating_sub(px(look().title_bar_height) + px(look().border_width) * 2) }
    }

    pub(super) fn total_height(&self) -> usize { self.height }

    /// The frame's rectangle: what the window covers, without its shadow.
    pub(super) fn frame(&self) -> look::Rect {
        [self.x, self.y, self.x + self.width as i32, self.y + self.total_height() as i32]
    }

    /// What the desktop draws around the client: the frame, or for a chromeless window its
    /// border line alone, whose corners and shadow match a frame's. One that covers the screen
    /// has no outline.
    pub(super) fn outline(&self) -> Option<look::Rect> {
        let frame = self.frame();
        if !self.chromeless { return Some(frame); }
        let (screen, line) = (ui().mode, pxi(look().border_line));
        let covers = frame[0] <= 0 && frame[1] <= 0 && frame[2] >= screen.width as i32 && frame[3] >= screen.height as i32;
        (!covers).then(|| [frame[0] - line, frame[1] - line, frame[2] + line, frame[3] + line])
    }

    /// The client's pixels, before the frame's rounded corners cut them.
    pub(super) fn content_rect(&self) -> look::Rect {
        let (x, y) = (self.content_x(), self.content_y());
        [x, y, x + self.content_width() as i32, y + self.content_height() as i32]
    }

    /// The side in pixels of the squares at the frame's corners that its curve cuts.
    pub(super) fn corners(&self) -> i32 {
        if self.outline().is_some_and(|frame| look().rounded(frame, pxi(1))) { pxi(look().radius) } else { 0 }
    }

    /// The title bar: what takes a press that moves the window.
    pub(super) fn title_rect(&self) -> look::Rect {
        let [x0, y0, x1, _] = self.frame();
        [x0, y0, x1, y0 + px(look().title_bar_height) as i32]
    }

    pub(super) fn hit_title(&self, mx: i32, my: i32) -> bool {
        if self.chromeless { return false; }
        let [x0, y0, x1, y1] = self.title_rect();
        mx >= x0 && mx < x1 && my >= y0 && my < y1
    }

    pub(super) fn hit_any(&self, mx: i32, my: i32) -> bool {
        mx >= self.x && mx < self.x + self.width as i32
            && my >= self.y && my < self.y + self.total_height() as i32
    }

    pub(super) fn hit_content(&self, mx: i32, my: i32) -> bool {
        mx >= self.content_x() && mx < self.content_x() + self.content_width() as i32
            && my >= self.content_y() && my < self.content_y() + self.content_height() as i32
            // The window's rounded corners cut the client's bottom corners: no client pixel
            // shows there, so the corner resizes.
            && (self.chromeless || look().contains(self.frame(), pxi(1), mx, my))
    }

    /// What the window paints: its frame and the shadow around it. The shadow only darkens
    /// what lies under it; no hit test reaches it.
    pub(super) fn bounds(&self) -> (i32, i32, i32, i32) {
        let [x0, y0, x1, y1] = self.outline().map_or(self.frame(), |frame| look().reach(frame, pxi(1)));
        (x0, y0, x1, y1)
    }

    /// What takes the window's clicks: its frame and, for a framed window, the resize margin
    /// around it.
    pub(super) fn input(&self) -> [i32; 4] {
        let [x0, y0, x1, y1] = self.frame();
        let g = if self.chromeless { 0 } else { px(RESIZE_GRAB) as i32 };
        [x0 - g, y0 - g, x1 + g, y1 + g]
    }

    /// The square that takes a control's clicks: one size, evenly spaced from the right,
    /// centred in the title bar.
    pub(super) fn control_rect(&self, control: Control) -> (i32, i32, usize, usize) {
        let place = self.controls().iter().position(|c| *c == control).unwrap_or(0) as i32;
        let (size, step) = (px(look().control_size), px(look().control_size + look().control_gap) as i32);
        let x = self.x + self.width as i32 - px(look().border_width) as i32 - (place + 1) * step;
        let y = self.y + (px(look().title_bar_height + look().border_width) - size) as i32 / 2;
        (x, y, size, size)
    }

    pub(super) fn control_at(&self, mx: i32, my: i32) -> Option<Control> {
        if self.chromeless { return None; }
        self.controls().iter().copied().find(|control| {
            let (bx, by, bw, bh) = self.control_rect(*control);
            mx >= bx && mx < bx + bw as i32 && my >= by && my < by + bh as i32
        })
    }

    pub(super) fn hit_resize_edge(&self, mx: i32, my: i32) -> Option<ResizeEdge> {
        // The grab margin expands outside the frame; it must never steal a
        // client's pixels, even when the chrome is scaled and the client isn't.
        // claim-lint:ok: tests/bwm_resize_content_test.py checks client corners at scales 1 and 2.
        // The controls lie inside the margin's reach at the frame's top: a press on one is the
        // control's.
        if self.chromeless || self.hit_content(mx, my) || self.control_at(mx, my).is_some() { return None; }

        let [x0, y0, x1, y1] = self.frame();
        let g = px(RESIZE_GRAB) as i32;

        // Must be within or near the window bounds
        let [ix0, iy0, ix1, iy1] = self.input();
        if mx < ix0 || mx >= ix1 || my < iy0 || my >= iy1 {
            return None;
        }

        let on_left = mx < x0 + g;
        let on_right = mx >= x1 - g;
        let on_top = my < y0 + g;
        let on_bottom = my >= y1 - g;

        match (on_left, on_right, on_top, on_bottom) {
            (true, _, true, _) => Some(ResizeEdge::TopLeft),
            (_, true, true, _) => Some(ResizeEdge::TopRight),
            (true, _, _, true) => Some(ResizeEdge::BottomLeft),
            (_, true, _, true) => Some(ResizeEdge::BottomRight),
            (true, _, _, _) => Some(ResizeEdge::Left),
            (_, true, _, _) => Some(ResizeEdge::Right),
            (_, _, true, _) => Some(ResizeEdge::Top),
            (_, _, _, true) => Some(ResizeEdge::Bottom),
            _ => None,
        }
    }
}


pub(super) fn discover_windows(
    windows: &mut Vec<Window>, screen_w: usize, screen_h: usize,
    next_order: &mut u32, win_defaults: &mut [WindowDefaults; MAX_DEFAULTS],
) -> bool {
    let mut win_infos = Vec::new();
    if session::list_windows(&mut win_infos).is_err() {
        return false;
    }

    sync_windows(windows, (screen_w, screen_h), next_order, win_defaults, &win_infos, monotonic_ms)
}

pub(super) fn sync_windows(
    windows: &mut Vec<Window>, (screen_w, screen_h): (usize, usize),
    next_order: &mut u32, win_defaults: &mut [WindowDefaults; MAX_DEFAULTS],
    win_infos: &[session::WindowInfo], now_ms: impl Fn() -> Option<u64>,
) -> bool {
    input::retain_windows(|id| win_infos.iter().any(|info| info.id == id));

    // Save defaults for windows about to be removed
    for w in windows.iter() {
        if !win_infos.iter().any(|info| info.id == w.window_id) {
            save_window_defaults(w, win_defaults);
        }
    }

    let before = windows.len();
    windows.retain(|w| win_infos.iter().any(|info| info.id == w.window_id));
    let removed = before > windows.len();

    let mut added = false;
    let mut changed = false;
    for info in win_infos {
        // The kernel holds a title to 64 bytes of whole characters.
        let title_len = (info.title_len as usize).min(info.title.len());
        let mut title = [0u8; 64];
        title[..title_len].copy_from_slice(&info.title[..title_len]);
        if let Some(w) = windows.iter_mut().find(|w| w.window_id == info.id) {
            if (w.title, w.title_len) != (title, title_len) {
                (w.title, w.title_len) = (title, title_len);
                changed = true;
            }
            let width = info.width as usize + if w.chromeless { 0 } else { px(look().border_width) * 2 };
            let height = info.height as usize + if w.chromeless { 0 } else { px(look().title_bar_height) + px(look().border_width) * 2 };
            if (w.width, w.height) != (width, height) {
                if let Some(right) = w.resize_right { w.x = right - width as i32; }
                if let Some(bottom) = w.resize_bottom { w.y = bottom - height as i32; }
                let old = (w.content_width() as u32, w.content_height() as u32);
                if let Some((to, back)) = w.moving.take().filter(|(to, _)| answers(old, to.size, (info.width, info.height))) {
                    (w.x, w.y, w.back) = (to.x, to.y, back);
                }
                let next = w.resize_queue.observed(old, (info.width, info.height));
                if let Some((width, height)) = next {
                    input::send_id(w.window_id, Input::Resize { width, height });
                }
                w.width = width;
                w.height = height;
                w.frame_checked = false;
                w.check_moved = 0;
                w.check_after_ms = now_ms().unwrap_or(0) + 150;
                changed = true;
            }
            continue;
        }

        let n = windows.len();

        // Chromeless windows (title prefix \x01) have no frame/chrome
        let chromeless = title_len > 0 && title[0] == 1;

        let total_w = if chromeless {
            info.width as usize
        } else {
            info.width as usize + px(look().border_width) * 2
        };
        let total_h = if chromeless {
            info.height as usize
        } else {
            info.height as usize + px(look().title_bar_height) + px(look().border_width) * 2
        };

        // Adopt published positions before saved defaults or initial placement.
        let remembered = find_window_defaults(&title, win_defaults).map(|(x, y, _, _)| (x, y));
        let (win_x, win_y, win_w, win_h) = match adopt::frame_origin(info, chromeless, ui().scale)
            .or(remembered.filter(|_| chromeless)) {
            Some((dx, dy)) => (dx, dy, total_w, total_h),
            None => {
                if chromeless && total_w >= screen_w && total_h >= screen_h {
                    (0i32, 0i32, total_w, total_h)
                } else if chromeless {
                    // Center small chromeless windows on screen
                    let cx = (screen_w as i32 - total_w as i32) / 2;
                    // Spotlight-style: 1/5 from top, or higher when that would pass the bottom.
                    let cy = (screen_h as i32 / 5).min(screen_h as i32 - total_h as i32);
                    (cx.max(0), cy.max(0), total_w, total_h)
                } else {
                    let taken: Vec<_> = windows.iter().filter(|w| !w.chromeless).map(|w| (w.x, w.y)).collect();
                    let (x, y) = placement::open_position(
                        [0, px(look().taskbar_height), screen_w,
                         screen_h.saturating_sub(px(look().taskbar_height) + px(look().appbar_height))],
                        [total_w, total_h], ui().scale, n, remembered, &taken,
                    );
                    (x, y, total_w, total_h)
                }
            }
        };

        print!("[bwm] Discovered window '{}' (id={}, {}x{}{}) at ({},{}) z={}\n",
            core::str::from_utf8(&title[usize::from(chromeless)..title_len]).unwrap_or("?"),
            info.id, info.width, info.height,
            if chromeless { " chromeless" } else { "" },
            win_x, win_y, info.z);

        let order = *next_order;
        *next_order += 1;
        windows.push(Window {
            x: win_x, y: win_y, width: win_w, height: win_h,
            title, title_len, opened_as: title, window_id: info.id,
            owner_pid: info.owner_pid,
            frame_checked: false,
            check_after_ms: 0,
            resize_queue: gesture::ResizeQueue::default(),
            resize_right: None,
            resize_bottom: None,
            back: None,
            moving: None,
            fixed: info.owner_pid == std::process::id(),
            check_moved: 0,
            creation_order: order,
            chromeless,
            hovered: None,
            held: false,
            published_stack: {
                use libbreenix::window::abi::win_flags;
                (info.flags & (win_flags::VISIBLE | win_flags::MINIMIZED) != 0).then_some((
                    info.z, info.flags & win_flags::MINIMIZED != 0,
                    info.flags & win_flags::FOCUSED != 0,
                ))
            },
        });
        added = true;
    }

    removed || added || changed
}

/// Publish each window's place: its content position, its stacking (z from the bottom) and
/// whether it is shown or minimized. Called after any change to them.
pub(super) fn update_kernel_z_order(windows: &[Window], stack: &Stack) {
    use libbreenix::window::abi::geometry_flags;
    // Clear the previous focus before publishing the next one, including when
    // discovery order differs from stacking order.
    for focused_pass in [false, true] {
        for win in windows {
            if let Some((z, minimized, focused)) = stack.state(win.window_id) {
                if focused != focused_pass { continue; }
                let flags = if minimized { geometry_flags::MINIMIZED } else { geometry_flags::VISIBLE }
                    | if focused { geometry_flags::FOCUSED } else { 0 };
                let _ = libbreenix::window::set_geometry(
                    win.window_id, win.content_x(), win.content_y(), z, flags,
                );
            }
        }
    }
}

/// Iterate metadata in the policy's bottom-to-top order.
pub(super) fn ordered_windows<'a>(windows: &'a [Window], stack: &'a Stack)
    -> impl DoubleEndedIterator<Item = &'a Window> + 'a
{
    stack.order().iter().filter_map(|id| windows.iter().find(|w| w.window_id == *id))
}

/// Resolve a policy id only at the existing index-based transport boundary.
pub(super) fn focus_index(windows: &[Window], stack: &Stack) -> usize {
    stack.focus().and_then(|id| windows.iter().position(|w| w.window_id == id))
        .unwrap_or(usize::MAX)
}
