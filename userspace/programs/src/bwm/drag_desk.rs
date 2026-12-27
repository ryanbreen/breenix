//! Drags between windows on the desktop: the requests windows send, the notices they get, the
//! label beside the pointer, and the pointer's shape over a window. `drag` holds the rule and
//! `drag_socket` the connections.
use super::*;
use breengel::drag::{self as wire, Request};
use compositor::Label;
use drag::{Drags, Heard, Notice};
use libgfx::surface::{Format, SurfaceError};
use libbui::drag::{label_rect, DragLabel};
use libbui::Theme;

pub(super) struct DragDesk {
    /// Absent on the login screen, which has one window, and where the socket cannot open: apps
    /// then drag within their own windows.
    server: Option<drag_socket::Server>,
    drags: Drags,
    /// The pointer each window asked for.
    shapes: std::collections::BTreeMap<u64, u32>,
    /// A window that has just been dropped on.
    landed: Option<u64>,
    /// The label is another drag's.
    fresh: bool,
    /// Where the label was and is, since the last frame.
    damage: Vec<[i32; 4]>,
}

impl DragDesk {
    pub(super) fn open(greeter: bool) -> Self {
        let server = if greeter { None } else {
            drag_socket::Server::open().map_err(|e| eprintln!("[bwm] drag socket: {e}")).ok()
        };
        Self { server, drags: Drags::default(), shapes: Default::default(), landed: None, fresh: false, damage: Vec::new() }
    }

    pub(super) fn append_poll(&self, fds: &mut Vec<io::PollFd>) {
        if let Some(server) = &self.server { server.append_poll(fds); }
    }
    pub(super) fn deadline(&self) -> Option<u64> { self.drags.deadline() }
    pub(super) fn active(&self) -> bool { self.drags.active() }
    pub(super) fn device(&self) -> Option<u32> { self.drags.device() }

    /// The window the last drop landed on, once: it comes to the front, so a question it asks is
    /// seen and gets the keys.
    pub(super) fn take_landed(&mut self) -> Option<u64> { self.landed.take() }

    /// Answer what windows have asked.
    pub(super) fn service(&mut self, fds: &[io::PollFd], routes: &mut pointer_route::Router, font: &Option<CachedFont>) {
        let Some(mut server) = self.server.take() else { return };
        let owners = || {
            let mut listed = Vec::new();
            let _ = session::list_windows(&mut listed);
            listed
        };
        server.service(fds, |peer| owners().iter().any(|w| w.owner_pid == peer), |peer, window, request| {
            let owned = owners().iter().any(|w| w.id == window && w.owner_pid == peer);
            self.answer(window, request, owned, routes, font)
        });
        self.server = Some(server);
    }

    fn answer(&mut self, window: u64, request: Request, owned: bool, routes: &mut pointer_route::Router, font: &Option<CachedFont>) -> Option<Vec<u8>> {
        match request {
            Request::Start(offer) => {
                // The window's own press becomes the desktop's.
                let device = owned.then(|| routes.hand_over(window)).flatten();
                if let Some(device) = device {
                    // libbui draws the label's words in the desktop's font.
                    if let Some(font) = font {
                        libbui::text::set_font(Some(CachedFont::with_default_cache(font.font().clone())), FontConfig::load().display_size);
                    }
                    let notices = self.drags.start(window, device, offer);
                    self.send(notices);
                    self.fresh = true;
                }
                return Some(wire::reply(device.map(|_| &[][..])));
            }
            Request::Read => return Some(wire::reply(self.drags.read(window).filter(|_| owned))),
            Request::Answer { answer, at } if owned => {
                let notices = self.drags.answer(window, answer, at);
                self.send(notices);
            }
            Request::Finish if owned => {
                let notices = self.drags.finish(window);
                self.send(notices);
            }
            Request::Pointer(shape) if owned => {
                let known = shape <= cursor_shape::RESIZE_NESW || matches!(shape, cursor_shape::TEXT | cursor_shape::HAND | cursor_shape::HIDDEN);
                self.shapes.insert(window, if known { shape } else { cursor_shape::ARROW });
            }
            _ => {}
        }
        None
    }

    fn send(&mut self, notices: Vec<Notice>) {
        for (window, heard) in notices {
            let input = match heard {
                Heard::Over { x, y, modifiers } => {
                    let Some((offer, _)) = self.drags.label() else { continue };
                    let mut kind = [0; 240];
                    kind[..offer.kind.len()].copy_from_slice(offer.kind.as_bytes());
                    Input::DragOver { x, y, modifiers, kind, len: offer.kind.len() as u32 }
                }
                Heard::Drop { x, y, modifiers, released } => {
                    self.landed = Some(window);
                    Input::DragDrop { x, y, modifiers, released }
                }
                Heard::Leave => Input::DragLeave,
                Heard::Ended => Input::DragEnded,
            };
            input::send_id(window, input);
        }
    }

    /// Tell the window under the pointer, and the one it left.
    pub(super) fn aim(&mut self, windows: &[Window], stack: &Stack, at: (i32, i32), modifiers: u32, screen_h: usize) {
        if !self.drags.active() { return; }
        let under = pointer_content_enabled(windows, stack, at, screen_h)
            .then(|| pointer_route::topmost(stack, &pointer_contents(windows), at)).flatten();
        let notices = self.drags.aim(under, at, modifiers);
        self.send(notices);
    }

    /// The button came up at `at`, its event's time. The event may have waited in the queue.
    pub(super) fn release(&mut self, at: u64) {
        let notices = self.drags.release(at, libbreenix::ui_clock::now_ns());
        self.send(notices);
    }

    /// End the drag without a drop. False when no drag was under way.
    pub(super) fn cancel(&mut self) -> bool {
        let active = self.drags.active();
        let notices = self.drags.cancel();
        self.send(notices);
        active
    }

    /// Windows may have closed, or a target taken too long.
    pub(super) fn settle(&mut self, windows: &[Window], stack: &Stack) {
        let open = |id: u64| windows.iter().any(|w| w.window_id == id);
        let notices = self.drags.settle(open, |id| open(id) && !stack.minimized(id), libbreenix::ui_clock::now_ns());
        self.send(notices);
        self.shapes.retain(|id, _| open(*id));
    }

    /// The pointer that the window holding it, or under it, asked for.
    pub(super) fn shape(&self, window: Option<u64>) -> u32 {
        window.and_then(|id| self.shapes.get(&id).copied()).unwrap_or(cursor_shape::ARROW)
    }

    /// Keep the label beside the pointer, and say whether that changes the screen.
    pub(super) fn follow(&mut self, gpu: &mut Compositor, at: (i32, i32)) -> bool {
        let scale = ui().scale as i32;
        let before = gpu.label.as_ref().map(|l| l.rect);
        let mut drawn = false;
        match self.drags.label() {
            None => gpu.label = None,
            Some((offer, copying)) => {
                if core::mem::take(&mut self.fresh) || gpu.label.as_ref().is_none_or(|l| l.copying != copying) {
                    drawn = true;
                    gpu.label = draw(&face(offer, copying), scale).map_err(|e| eprintln!("[bwm] drag label: {e:?}")).ok();
                }
                if let Some(label) = &mut gpu.label {
                    let size = (label.rect[2] - label.rect[0], label.rect[3] - label.rect[1]);
                    let r = label_rect((gpu.desktop.width() as i32, gpu.desktop.height() as i32), at, size, scale);
                    label.rect = [r.x, r.y, r.right(), r.bottom()];
                }
            }
        }
        let after = gpu.label.as_ref().map(|l| l.rect);
        if drawn || before != after {
            self.damage.extend([before, after].into_iter().flatten().map(|r| look().reach(r, scale)));
        }
        !self.damage.is_empty()
    }

    /// The part of the screen the label has changed since the last frame.
    pub(super) fn take_damage(&mut self) -> Vec<[i32; 4]> { core::mem::take(&mut self.damage) }

    /// The label for the desktop's tree: its words, how many it drags, and whether it copies.
    pub(super) fn label(&self) -> Option<(String, u32, bool)> {
        self.drags.label().map(|(offer, copying)| (face(offer, copying).text(), offer.count, copying))
    }
}

/// A label's pixels: its edge, its fill, and its words.
fn draw(label: &DragLabel<'_>, scale: i32) -> Result<Label, SurfaceError> {
    let theme = Theme::active();
    let (w, h) = label.size(theme);
    let (pw, ph, line) = (w * scale, h * scale, pxi(look().border_line));
    let mut face = Surface::new(pw as usize, ph as usize, Format::BGRX)?;
    face.batch(|fb| {
        fb.clear(rgb(look().style(false).border));
        libgfx::shapes::fill_rect(fb, line, line, pw - 2 * line, ph - 2 * line, theme.widget_bg);
        label.draw_face(fb, libbui::Rect::new(0, 0, w, h), theme);
    });
    Ok(Label { face, copying: label.copying, rect: [0, 0, pw, ph] })
}

fn face(offer: &wire::Offer, copying: bool) -> DragLabel<'_> {
    DragLabel { icon: offer.icon, name: &offer.name, count: offer.count as usize, copying }
}
