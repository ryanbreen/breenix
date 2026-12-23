//! The question about a stuck app (ruling DEV-658 (3)): the toolkit's dialog, filling a window of
//! its own, whose frame gives it its corners and shadow.

use libbui::widget::dialog::{Dialog, DialogEvent, Kind};
use libbui::{InputState, KeyInput, Rect, Theme};

pub(super) const WAIT: u32 = 0;
pub(super) const FORCE_QUIT: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Wait,
    ForceQuit,
}

/// Room for the dialog's widest panel, whose place in it sets the window's size.
const ROOM: i32 = 4096;

pub(super) struct Question {
    dialog: Dialog,
    size: (u32, u32),
}

impl Question {
    /// `name` is not responding: Wait, the default, or Force Quit.
    pub(super) fn new(name: &str, theme: &Theme) -> Self {
        let mut dialog = Dialog::new(&format!("{name} is not responding"), "If you force it to quit, any unsaved work will be lost.")
            .button(FORCE_QUIT, "Force Quit", Kind::Destructive)
            .button(WAIT, "Wait", Kind::Default)
            .open(Rect::new(0, 0, ROOM, ROOM), theme);
        // The panel's border and rounded corners fall outside the window, which has its own.
        let edge = theme.group.radius.max(theme.border_width);
        let panel = dialog.panel();
        dialog.layout(Rect::new(-panel.x - edge, -panel.y - edge, ROOM, ROOM));
        Self { dialog, size: ((panel.w - 2 * edge) as u32, (panel.h - 2 * edge) as u32) }
    }

    /// The window's size in logical units.
    pub(super) fn size(&self) -> (u32, u32) {
        self.size
    }

    pub(super) fn dialog(&self) -> &Dialog {
        &self.dialog
    }

    pub(super) fn key(&mut self, input: &KeyInput<'_>) -> Option<Answer> {
        answer(self.dialog.key(input))
    }

    /// The pointer at a logical point of the window: whether the left button is down, and whether
    /// it was before this event.
    pub(super) fn pointer(&mut self, x: i32, y: i32, down: bool, was: bool) -> Option<Answer> {
        answer(self.dialog.update(&InputState::from_raw(x, y, u32::from(down), u32::from(was), 0)))
    }

    /// The pointer was taken away: a button held down is let go without answering.
    pub(super) fn cancel(&mut self) {
        self.pointer(-1, -1, false, true);
    }
}

fn answer(event: DialogEvent) -> Option<Answer> {
    match event {
        DialogEvent::Chose(FORCE_QUIT) => Some(Answer::ForceQuit),
        DialogEvent::Chose(_) => Some(Answer::Wait),
        DialogEvent::None => None,
    }
}
