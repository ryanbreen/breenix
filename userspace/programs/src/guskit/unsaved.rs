//! The question before a drawing closes, or Gus Kit does (ruling DEV-650 (3)): about unsaved work, and about drawings that
//! somebody else has open. Don't Save does what was asked, Cancel keeps all as it is, and Save saves first, asking for a name
//! if the drawing is unnamed, and then does what was asked. After a save that fails or is cancelled, the drawing stays open and
//! the question comes back, with the reason under it if the save failed.
//!
//! About more than one unsaved drawing there is one question with all their names, and Save All saves one after another.
use libbui::widget::dialog::{unsaved, Dialog, DialogEvent, Kind};
use libbui::{Rect, Theme};

/// What the person asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Quit,
    /// Close the tab in front.
    Close,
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
    /// Bring the drawing with that number to the front, and save it.
    Next(u32),
    /// Ask anew about the drawings that are left, for some may be saved by now.
    Again,
}

/// What the question is about.
pub struct About<'a> {
    pub pending: Pending,
    /// The unsaved drawings: the number of each, and its name if it has a file.
    pub unsaved: Vec<(u32, Option<String>)>,
    /// What those are called that have no file, in the same order.
    pub untitled: Vec<String>,
    /// Who else has drawings open that would close, in a sentence.
    pub guests: Option<String>,
    /// Whether what is not saved is open again the next time.
    pub returns: bool,
    pub window: Rect,
    pub theme: &'a Theme,
}

pub struct Question {
    pub dialog: Dialog,
    pub pending: Pending,
    pub phase: Phase,
    /// Of more than one drawing, those that are not saved yet.
    left: Vec<u32>,
}

/// So many names are in the question, and of more than these the number.
const NAMES: usize = 8;

impl Question {
    pub fn ask(about: About<'_>) -> Self {
        let About { pending, unsaved: drawings, untitled, guests, returns, window, theme } = about;
        let kept = match pending {
            Pending::Quit if returns => "What you don\u{2019}t save is open again as it is now the next time.".into(),
            _ => format!("If you don\u{2019}t save, a copy stays in \u{201c}{}\u{201d}.", super::versions::FOLDER),
        };
        let with_guests = |text: String| guests.iter().fold(text, |text, guests| if text.is_empty() { guests.clone() } else { format!("{guests} {text}") });
        let dialog = match &drawings[..] {
            [] => {
                let (title, button) = if pending == Pending::Quit { ("Quit Gus Kit?", "Quit") } else { ("Close this drawing?", "Close") };
                Dialog::new(title, &with_guests(String::new())).button(unsaved::CANCEL, "Cancel", Kind::Cancel).button(unsaved::DONT_SAVE, button, Kind::Default)
            }
            [(_, name)] => Dialog::unsaved_changes(name.as_deref(), "drawing").message(&with_guests(kept)),
            many => {
                let mut names: Vec<_> = many.iter().zip(untitled).map(|((_, name), untitled)| format!("\u{201c}{}\u{201d}", name.clone().unwrap_or(untitled))).collect();
                let more = names.len().saturating_sub(NAMES);
                if more > 0 { names.truncate(NAMES); names.push(format!("{more} more")); }
                let last = names.pop().unwrap_or_default();
                let comma = if names.len() > 1 { "," } else { "" };
                Dialog::new(&format!("Save changes to {} drawings?", many.len()), &with_guests(format!("{}{comma} and {last} are not saved. {kept}", names.join(", "))))
                    .button(unsaved::DONT_SAVE, "Don\u{2019}t Save", Kind::Destructive)
                    .shortcut(unsaved::DONT_SAVE, b'd')
                    .button(unsaved::CANCEL, "Cancel", Kind::Cancel)
                    .button(unsaved::SAVE, "Save All", Kind::Default)
            }
        };
        let left = if drawings.len() > 1 { drawings.into_iter().map(|(id, _)| id).collect() } else { Vec::new() };
        Self { dialog: dialog.open(window, theme), pending, phase: Phase::Asking, left }
    }

    /// The step an answer leads to; `named` is whether the drawing in front has a file to save to.
    pub fn answer(&mut self, event: DialogEvent, named: bool) -> Step {
        if self.phase != Phase::Asking { return Step::Wait; }
        match event {
            DialogEvent::Chose(unsaved::DONT_SAVE) => Step::Proceed(self.pending),
            DialogEvent::Chose(unsaved::CANCEL) => Step::Dismiss,
            DialogEvent::Chose(unsaved::SAVE) => match self.left.first() { Some(&id) => Step::Next(id), None => self.save(named) },
            _ => Step::Wait,
        }
    }
    /// The drawing in front is saved now.
    pub fn save(&mut self, named: bool) -> Step {
        self.dialog.set_error(None);
        self.phase = if named { Phase::Saving } else { Phase::Naming };
        if named { Step::Save } else { Step::Name }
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
        if self.left.is_empty() { Step::Wait } else { Step::Again }
    }

    /// The save finished: go on with the next drawing, or with what was asked, or ask again with the reason it failed.
    pub fn saved(&mut self, result: Result<(), &str>) -> Step {
        if self.phase != Phase::Saving { return Step::Wait; }
        match result {
            Ok(()) => {
                if !self.left.is_empty() { self.left.remove(0); }
                self.left.first().map_or(Step::Proceed(self.pending), |&id| Step::Next(id))
            }
            Err(reason) => {
                self.phase = Phase::Asking;
                self.dialog.set_error(Some(reason));
                if self.left.is_empty() { Step::Wait } else { Step::Again }
            }
        }
    }

    /// Whether the dialog is drawn: not while the picker asks for a name.
    pub fn shown(&self) -> bool { self.phase != Phase::Naming }
}
