//! The terminal's Command shortcuts. Command is the terminal's one shortcut key: Control
//! chords go to the program (Control C interrupts, Control W erases a word), so
//! these match under `Primary::Command`.

use libbui::shortcut::{Primary, Shortcut};
use libbui::{Key, KeyInput};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Paste,
    /// Clear the history and the screen, keeping the prompt's line.
    Clear,
    NewTab,
    NewWindow,
    CloseTab,
    Quit,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

pub const TABLE: [(Shortcut, Action); 10] = [
    (Shortcut::cmd(b'c'), Action::Copy),
    (Shortcut::cmd(b'v'), Action::Paste),
    (Shortcut::cmd(b'k'), Action::Clear),
    (Shortcut::cmd(b't'), Action::NewTab),
    (Shortcut::cmd(b'n'), Action::NewWindow),
    (Shortcut::cmd(b'w'), Action::CloseTab),
    (Shortcut::cmd(b'q'), Action::Quit),
    (Shortcut::cmd(b'+'), Action::ZoomIn),
    (Shortcut::cmd(b'-'), Action::ZoomOut),
    (Shortcut::cmd(b'0'), Action::ZoomReset),
];

/// Shift with Page Up scrolls the history one page back, and with Page Down -1. With another
/// modifier the key is the program's.
pub fn pages(input: &KeyInput<'_>) -> Option<isize> {
    match input.key {
        _ if !input.shift || input.ctrl || input.alt || input.logo => None,
        Key::PageUp => Some(1),
        Key::PageDown => Some(-1),
        _ => None,
    }
}

/// What a key press is to the terminal. A Command chord gives `Some`, holding its action if it
/// has one, and the terminal keeps it; other keys, Control chords included, give no value
/// and go to the program.
pub fn route(input: &KeyInput<'_>) -> Option<Option<Action>> {
    if !Primary::Command.held(input) {
        return None;
    }
    Some(TABLE.iter().find(|(shortcut, _)| shortcut.matches_with(input, Primary::Command)).map(|&(_, action)| action))
}
