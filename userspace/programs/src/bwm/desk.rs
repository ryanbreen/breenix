use super::*;

// ─── Window Defaults (Position/Size Memory) ─────────────────────────────────

pub(super) struct WindowDefaults {
    pub(super) title: [u8; 32],
    pub(super) title_len: usize,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) valid: bool,
}

pub(super) fn save_window_defaults(win: &Window, defaults: &mut [WindowDefaults; MAX_DEFAULTS]) {
    let mut slot = None;
    for i in 0..MAX_DEFAULTS {
        if defaults[i].valid
            && defaults[i].title_len == win.title_len
            && defaults[i].title[..win.title_len] == win.title[..win.title_len]
        {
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
        defaults[i].title = win.title;
        defaults[i].title_len = win.title_len;
        defaults[i].x = win.x;
        defaults[i].y = win.y;
        defaults[i].width = win.width;
        defaults[i].height = win.height;
        defaults[i].valid = true;
    }
}

pub(super) fn find_window_defaults(
    title: &[u8], title_len: usize, defaults: &[WindowDefaults; MAX_DEFAULTS],
) -> Option<(i32, i32, usize, usize)> {
    for d in defaults.iter() {
        if d.valid && d.title_len == title_len && d.title[..d.title_len] == title[..title_len] {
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
    pub(super) title: [u8; 32],
    pub(super) title_len: usize,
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
    /// Composed frames whose check found this client had committed again since the frame
    /// sampled it.
    pub(super) check_moved: u32,
    /// Stable ordering for appbar (assigned at discovery time)
    pub(super) creation_order: u32,
    /// Chromeless windows have no title bar, border, or chrome buttons.
    /// Detected by title prefix \x01.
    pub(super) chromeless: bool,
    pub(super) published_stack: Option<(u32, bool, bool)>,
    /// The control the pointer is over.
    pub(super) hovered: Option<Control>,
}

/// A button in a window's title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control { Minimize, Close }

impl Control {
    /// The controls from the title bar's right end.
    pub(super) const ALL: [Control; 2] = [Control::Close, Control::Minimize];
}

impl Window {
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

    /// The client's pixels, before the frame's rounded corners cut them.
    pub(super) fn content_rect(&self) -> look::Rect {
        let (x, y) = (self.content_x(), self.content_y());
        [x, y, x + self.content_width() as i32, y + self.content_height() as i32]
    }

    /// The side in pixels of the squares at the frame's corners that its curve cuts.
    pub(super) fn corners(&self) -> i32 {
        if self.chromeless || !look().rounded(self.frame(), pxi(1)) { 0 } else { pxi(look().radius) }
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
        let frame = self.frame();
        let [x0, y0, x1, y1] = if self.chromeless { frame } else { look().reach(frame, pxi(1)) };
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
        let place = Control::ALL.iter().position(|c| *c == control).unwrap_or(0) as i32;
        let (size, step) = (px(look().control_size), px(look().control_size + look().control_gap) as i32);
        let x = self.x + self.width as i32 - px(look().border_width) as i32 - (place + 1) * step;
        let y = self.y + (px(look().title_bar_height + look().border_width) - size) as i32 / 2;
        (x, y, size, size)
    }

    pub(super) fn close_btn_rect(&self) -> (i32, i32, usize, usize) { self.control_rect(Control::Close) }

    pub(super) fn minimize_btn_rect(&self) -> (i32, i32, usize, usize) { self.control_rect(Control::Minimize) }

    pub(super) fn hit_close_button(&self, mx: i32, my: i32) -> bool {
        let (bx, by, bw, bh) = self.close_btn_rect();
        mx >= bx && mx < bx + bw as i32 && my >= by && my < by + bh as i32
    }

    pub(super) fn hit_minimize_button(&self, mx: i32, my: i32) -> bool {
        let (bx, by, bw, bh) = self.minimize_btn_rect();
        mx >= bx && mx < bx + bw as i32 && my >= by && my < by + bh as i32
    }

    pub(super) fn control_at(&self, mx: i32, my: i32) -> Option<Control> {
        if self.chromeless { return None; }
        if self.hit_close_button(mx, my) { Some(Control::Close) }
        else if self.hit_minimize_button(mx, my) { Some(Control::Minimize) }
        else { None }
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
    let mut resized = false;
    for info in win_infos {
        if let Some(w) = windows.iter_mut().find(|w| w.window_id == info.id) {
            let width = info.width as usize + if w.chromeless { 0 } else { px(look().border_width) * 2 };
            let height = info.height as usize + if w.chromeless { 0 } else { px(look().title_bar_height) + px(look().border_width) * 2 };
            if (w.width, w.height) != (width, height) {
                if let Some(right) = w.resize_right { w.x = right - width as i32; }
                if let Some(bottom) = w.resize_bottom { w.y = bottom - height as i32; }
                let old = (w.content_width() as u32, w.content_height() as u32);
                let next = w.resize_queue.observed(old, (info.width, info.height));
                if let Some((width, height)) = next {
                    input::send_id(w.window_id, Input::Resize { width, height });
                }
                w.width = width;
                w.height = height;
                w.frame_checked = false;
                w.check_moved = 0;
                w.check_after_ms = now_ms().unwrap_or(0) + 150;
                resized = true;
            }
            continue;
        }

        let n = windows.len();
        let mut title = [0u8; 32];
        let title_len = (info.title_len as usize).min(32);
        title[..title_len].copy_from_slice(&info.title[..title_len]);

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
        let (win_x, win_y, win_w, win_h) = match adopt::frame_origin(info, chromeless, ui().scale)
            .map(|(x, y)| (x, y, total_w, total_h))
            .or_else(|| find_window_defaults(
            &title[..title_len], title_len, win_defaults,
        )) {
            Some((dx, dy, _, _)) => (dx, dy, total_w, total_h),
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
                    let (x, y) = placement::cascade_position(
                        [0, px(look().taskbar_height), screen_w,
                         screen_h.saturating_sub(px(look().taskbar_height) + px(look().appbar_height))],
                        [total_w, total_h], ui().scale, n,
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
            title, title_len, window_id: info.id,
            owner_pid: info.owner_pid,
            frame_checked: false,
            check_after_ms: 0,
            resize_queue: gesture::ResizeQueue::default(),
            resize_right: None,
            resize_bottom: None,
            check_moved: 0,
            creation_order: order,
            chromeless,
            hovered: None,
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

    removed || added || resized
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
