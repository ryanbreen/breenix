//! The window of one of bwm's own dialogs (`question`): bwm draws it and answers its events in
//! the main loop, as an app would in its own.
use super::*;
use breengel::{buttons, Event, Handled};
use libbui::Theme;
use question::{Question, DISMISS};

/// How soon to draw the dialog again when its window had no free buffer.
const REDRAW_NS: u64 = 16_000_000;

pub(super) struct Panel {
    window: breengel::Window,
    question: Question,
    /// The UI scale it was opened at.
    scale: i32,
    /// Whether it has its place on the screen.
    placed: bool,
    /// When to draw it, if it changed.
    draw: Option<u64>,
}

impl Panel {
    /// Open the dialog that `ask` makes in the session's look, in a window called `title`.
    pub(super) fn open(title: &[u8], ask: impl FnOnce(&Theme) -> Question, now: u64) -> Result<Self, libbreenix::error::Error> {
        // The window takes the session's look, and the dialog is measured in it.
        breengel::look::apply();
        let question = ask(Theme::active());
        let (w, h) = question.size();
        let scale = ui().scale as u32;
        let window = breengel::Window::new_without_fonts(title, w * scale, h * scale)?;
        let mut panel = Self { window, question, scale: scale as i32, placed: false, draw: Some(now) };
        panel.draw(now);
        Ok(panel)
    }

    /// Whether the display has changed scale since it opened, so that it is to be opened again.
    pub(super) fn outgrown(&self) -> bool {
        self.scale != ui().scale as i32
    }

    /// Put a dialog just opened in the middle of `over`, inside the work area. The caller stacks
    /// the window returned in front of the others.
    pub(super) fn place(&mut self, windows: &mut [Window], over: [i32; 4]) -> Option<u64> {
        if self.placed { return None; }
        let own = windows.iter_mut().find(|w| w.window_id == self.window.id())?;
        let work = ui().layout.work;
        let place = |from: i32, to: i32, size: usize, start: i32, room: usize| {
            ((from + to - size as i32) / 2).min(start + room as i32 - size as i32).max(start)
        };
        let [x0, y0, x1, y1] = over;
        own.x = place(x0, x1, own.width, work.x, work.width);
        own.y = place(y0, y1, own.height, work.y, work.height);
        self.placed = true;
        Some(own.window_id)
    }

    /// Handle the window's events: the answer, if one gives it. Without one, it is drawn if it
    /// changed.
    pub(super) fn service(&mut self, now: u64) -> Option<u32> {
        let scale = self.scale;
        let (question, mut answer, mut changed) = (&mut self.question, None, false);
        let count = self.window.dispatch(|delivered| {
            if answer.is_some() { return Handled::NoChange; }
            if let Event::AppearanceChanged { .. } = delivered.event {
                changed = true;
                return Handled::Redraw;
            }
            let at = |v: i32| v.div_euclid(scale);
            answer = match &delivered.event {
                Event::CloseRequested => Some(DISMISS),
                Event::MouseButton { button: buttons::LEFT, pressed, x, y } => question.pointer(at(*x), at(*y), *pressed, !*pressed),
                Event::MouseMove { x, y } | Event::PointerLeave { x, y } => question.pointer(at(*x), at(*y), false, false),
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
        if answer.is_none() { self.draw(now); }
        answer
    }

    /// Draw the dialog if it changed and a buffer is free. bwm releases the buffers itself, by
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

    /// When to look at it again.
    pub(super) fn deadline(&self) -> Option<u64> {
        self.draw
    }
}
