//! Closing a window, whichever control asks (ruling DEV-658 (4)), and the window that asks about
//! a stuck app. `close` holds the rule and `question` the dialog.
use super::*;
use breengel::{buttons, Event, Handled};
use libbui::{InputState, Theme};
use question::{Answer, Question};

/// How soon to draw the question again when its window had no free buffer.
const REDRAW_NS: u64 = 16_000_000;

/// The question's window.
struct Panel {
    window: breengel::Window,
    question: Question,
    /// The app's name in it.
    name: String,
    /// The UI scale it was opened at.
    scale: i32,
    /// Whether it has its place over the window it is about.
    placed: bool,
    /// When to draw it, if it changed.
    draw: Option<u64>,
}

pub(super) struct Closer {
    close: close::Close,
    panel: Option<Panel>,
}

/// What the windows of `owner` show it has done, read from the kernel now: a window it has just
/// opened counts, though the main loop has not discovered it yet.
fn shown(owner: u32) -> Vec<close::Shown> {
    let mut listed = Vec::new();
    if session::list_windows(&mut listed).is_err() { return Vec::new(); }
    let mut shown: Vec<_> = listed.iter().filter(|w| w.owner_pid == owner).filter_map(|w| {
        let (commit, meta) = libbreenix::window::read_meta(w.id).ok()?;
        Some(close::Shown { window: w.id, commit, handled: meta.processed_serial })
    }).collect();
    shown.sort_by_key(|s| s.window);
    shown
}

/// The app's name in the question: its window's title.
fn name(window: &Window) -> String {
    let title = String::from_utf8_lossy(&window.title[..window.title_len]);
    // A chromeless window's title starts with a mark; a cut one may end inside a character.
    let title = title.trim_start_matches('\x01').trim_end_matches('\u{fffd}').trim();
    if title.is_empty() { "This app".into() } else { title.into() }
}

impl Closer {
    pub(super) fn new() -> Self {
        let own = libbreenix::process::getpid().map_or(0, |pid| pid.raw() as u32);
        Self { close: close::Close::for_process(own), panel: None }
    }

    /// Close `windows[index]`, for the close button and the close hotkey, and for a control added
    /// later. The app gets the request, and closing a stuck one also asks about it.
    pub(super) fn close(&mut self, windows: &[Window], index: usize) {
        let Some(window) = windows.get(index) else { return };
        // Read what it has done before it can answer this request.
        let shown = shown(window.owner_pid);
        let now = libbreenix::ui_clock::now_ns();
        let stuck = self.close.request(window.window_id, window.owner_pid, shown, now);
        send_to(windows, index, Input::Close);
        if stuck {
            // A new window opens in front, with the focus.
            self.panel = None;
            self.ask(name(window), now);
        }
    }

    fn ask(&mut self, name: String, now: u64) {
        match Panel::open(name, now) {
            Ok(panel) => self.panel = Some(panel),
            Err(error) => {
                eprintln!("[bwm] cannot ask about a stuck app: {error}");
                self.close.wait();
            }
        }
    }

    /// Put a question just opened over the window it is about, inside the work area. The caller
    /// stacks the window returned in front of the others, a stuck chromeless one included.
    pub(super) fn place(&mut self, windows: &mut [Window]) -> Option<u64> {
        let panel = self.panel.as_mut().filter(|p| !p.placed)?;
        let (about, _) = self.close.asking()?;
        let [x0, y0, x1, y1] = windows.iter().find(|w| w.window_id == about)?.frame();
        let own = windows.iter_mut().find(|w| w.window_id == panel.window.id())?;
        let work = ui().layout.work;
        let place = |from: i32, to: i32, size: usize, start: i32, room: usize| {
            ((from + to - size as i32) / 2).min(start + room as i32 - size as i32).max(start)
        };
        own.x = place(x0, x1, own.width, work.x, work.width);
        own.y = place(y0, y1, own.height, work.y, work.height);
        panel.placed = true;
        Some(own.window_id)
    }

    /// Withdraw the question if its app has answered or gone, and act on its answer.
    pub(super) fn service(&mut self, windows: &[Window]) {
        let now = libbreenix::ui_clock::now_ns();
        self.close.retain(&windows.iter().map(|w| (w.window_id, w.owner_pid)).collect::<Vec<_>>());
        if let Some((_, owner)) = self.close.asking() {
            if self.close.deadline().is_some_and(|at| now >= at) {
                self.close.look(&shown(owner), now);
            }
        }
        let Some((about, owner)) = self.close.asking() else {
            self.panel = None;
            return;
        };
        // The display changed scale: ask again at the new one.
        if let Some(panel) = self.panel.take_if(|p| p.scale != ui().scale as i32) {
            self.ask(panel.name, now);
        }
        let Some(panel) = &mut self.panel else { return };
        match panel.answer(now) {
            None => panel.draw(now),
            Some(Answer::Wait) => {
                self.close.wait();
                self.panel = None;
            }
            Some(Answer::ForceQuit) => {
                // The window must still be this process's, so that its pid is still the app's.
                let mut listed = Vec::new();
                let owns = session::list_windows(&mut listed).is_ok()
                    && listed.iter().any(|w| w.id == about && w.owner_pid == owner);
                if let Some(pid) = self.close.force_quit(&shown(owner), now).filter(|_| owns) {
                    let _ = signal::kill(pid as i32, signal::SIGKILL);
                }
                self.panel = None;
            }
        }
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        self.close.deadline().into_iter().chain(self.panel.as_ref().and_then(|p| p.draw)).min()
    }
}

impl Panel {
    fn open(name: String, now: u64) -> Result<Self, libbreenix::error::Error> {
        // The window takes the session's look, and the question is measured in it.
        breengel::look::apply();
        let question = Question::new(&name, Theme::active());
        let (w, h) = question.size();
        let scale = ui().scale as u32;
        let window = breengel::Window::new_without_fonts(b"Not Responding", w * scale, h * scale)?;
        let mut panel = Self { window, question, name, scale: scale as i32, placed: false, draw: Some(now) };
        panel.draw(now);
        Ok(panel)
    }

    /// Handle the window's events: the answer, if one gives it. Its close button waits.
    fn answer(&mut self, now: u64) -> Option<Answer> {
        let scale = self.scale;
        let (question, mut answer, mut changed) = (&mut self.question, None, false);
        let count = self.window.dispatch(|delivered| {
            if answer.is_some() { return Handled::NoChange; }
            let pointer = |x: i32, y: i32, down: bool, was: bool| InputState::from_raw(
                x.div_euclid(scale), y.div_euclid(scale), u32::from(down), u32::from(was), delivered.time_ns / 1_000_000);
            answer = match &delivered.event {
                Event::CloseRequested => Some(Answer::Wait),
                Event::MouseButton { button: buttons::LEFT, pressed, x, y } => question.pointer(&pointer(*x, *y, *pressed, !*pressed)),
                Event::MouseMove { x, y } | Event::PointerLeave { x, y } => question.pointer(&pointer(*x, *y, false, false)),
                Event::PointerCancel => { question.cancel(); None }
                event => match event.key_input() {
                    Some(key) => question.key(&key),
                    None => return Handled::NoChange,
                },
            };
            if !question.dialog().last_update_redraw() { return Handled::NoChange; }
            changed = true;
            Handled::Redraw
        });
        if changed {
            self.draw = Some(now);
        } else if self.draw.is_none() && count.is_ok_and(|n| n != 0) {
            let _ = self.window.commit_no_change();
        }
        answer
    }

    /// Draw the question if it changed and a buffer is free. bwm releases the buffers itself, by
    /// composing, so waiting for one here would not end.
    fn draw(&mut self, now: u64) {
        if self.draw.is_none() { return; }
        let window = &mut self.window;
        let drawn = window.acquire(0).and_then(|_| {
            self.question.dialog().draw(window.surface()?, Theme::active());
            window.present()
        });
        self.draw = drawn.is_err().then(|| now.saturating_add(REDRAW_NS));
    }
}
