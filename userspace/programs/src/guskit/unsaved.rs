//! The unsaved-changes question (ruling DEV-650 (3)): Don't Save does what was asked, Cancel
//! keeps the drawing open, and Save saves first, asking for a name if the drawing is unnamed,
//! then does what was asked. After a save that fails or is cancelled, the drawing stays open
//! and the question comes back, with the reason under it if the save failed.
use libbui::widget::dialog::{unsaved, Dialog, DialogEvent};
use libbui::{Rect, Theme};

/// What the person asked for when the drawing had unsaved changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Quit, New, Open, OpenVersion, Join,
    /// A new drawing from the template at that place in `templates::TEMPLATES`.
    Template(usize),
    /// A new drawing from the template of one's own that `shelf::Shelf::wanted` names.
    Own,
}

/// Where the question stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Shown, waiting for an answer.
    Asking,
    /// Hidden while the file picker asks for a name, or while the save asks about a file there.
    Naming,
    /// Shown while the save runs; it takes no input.
    Saving,
}

/// What the app does after an answer or a save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keep waiting: the question stays.
    Wait,
    /// Close the question and keep the drawing.
    Dismiss,
    /// Close the question and do what was asked.
    Proceed(Pending),
    /// Save to the drawing's own file.
    Save,
    /// Ask for a name with the file picker, then save there.
    Name,
}

pub struct Question {
    pub dialog: Dialog,
    pub pending: Pending,
    pub phase: Phase,
}

impl Question {
    /// Ask about the drawing called `name` (absent for a drawing not yet saved), over `window`.
    pub fn ask(pending: Pending, name: Option<&str>, window: Rect, theme: &Theme) -> Self {
        let kept = format!("If you don\u{2019}t save, a copy stays in \u{201c}{}\u{201d}.", super::versions::FOLDER);
        Self { dialog: Dialog::unsaved_changes(name, "drawing").message(&kept).open(window, theme), pending, phase: Phase::Asking }
    }

    /// The step an answer leads to; `named` is whether the drawing has a file to save to.
    pub fn answer(&mut self, event: DialogEvent, named: bool) -> Step {
        if self.phase != Phase::Asking { return Step::Wait; }
        match event {
            DialogEvent::Chose(unsaved::DONT_SAVE) => Step::Proceed(self.pending),
            DialogEvent::Chose(unsaved::CANCEL) => Step::Dismiss,
            DialogEvent::Chose(unsaved::SAVE) if named => { self.phase = Phase::Saving; self.dialog.set_error(None); Step::Save }
            DialogEvent::Chose(unsaved::SAVE) => { self.phase = Phase::Naming; Step::Name }
            _ => Step::Wait,
        }
    }

    /// The picker gave a name, or the question about a file there an answer: the save has started.
    pub fn named(&mut self) {
        if self.phase == Phase::Naming { self.phase = Phase::Saving; self.dialog.set_error(None); }
    }

    /// The save found another file at its name, and asks about it.
    pub fn renaming(&mut self) {
        if self.phase == Phase::Saving { self.phase = Phase::Naming; }
    }

    /// The picker closed without a name, or the question about a file there was cancelled.
    pub fn naming_cancelled(&mut self) -> Step {
        if self.phase != Phase::Naming { return Step::Wait; }
        self.phase = Phase::Asking;
        self.dialog.set_error(None);
        Step::Wait
    }

    /// The save finished: do what was asked, or ask again with the reason it failed.
    pub fn saved(&mut self, result: Result<(), &str>) -> Step {
        if self.phase != Phase::Saving { return Step::Wait; }
        match result {
            Ok(()) => Step::Proceed(self.pending),
            Err(reason) => {
                self.phase = Phase::Asking;
                self.dialog.set_error(Some(reason));
                Step::Wait
            }
        }
    }

    /// Whether the dialog is drawn: not while the picker asks for a name.
    pub fn shown(&self) -> bool { self.phase != Phase::Naming }
}
