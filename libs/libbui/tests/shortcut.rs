use libbui::shortcut::{types_text, Primary, Shortcut};
use libbui::{Key, KeyInput};

fn cmd(text: &str, shift: bool) -> KeyInput<'_> {
    KeyInput::text(text).with_modifiers(shift, false, false, true)
}
fn ctrl(text: &str, shift: bool) -> KeyInput<'_> {
    KeyInput::text(text).with_modifiers(shift, true, false, false)
}

#[test]
fn command_and_control_match_by_the_letter_typed() {
    let undo = Shortcut::cmd(b'Z');
    let redo = Shortcut::cmd_shift(b'z');
    // Command carries the letter; Control carries the control byte for it.
    assert!(undo.matches(&cmd("z", false)));
    assert!(undo.matches(&ctrl("\x1a", false)));
    assert!(!undo.matches(&cmd("Z", true)), "Shift Z is redo, not undo");
    assert!(redo.matches(&cmd("Z", true)));
    assert!(redo.matches(&ctrl("\x1a", true)));
    assert!(!undo.matches(&KeyInput::text("z")), "a bare letter is typing");
    assert!(!undo.matches(&cmd("x", false)));
    // Shifted punctuation matches its key; zoom in takes = with or without Shift.
    assert!(Shortcut::cmd_shift(b'.').matches(&cmd(">", true)));
    assert!(Shortcut::cmd(b'+').matches(&cmd("=", false)));
    assert!(Shortcut::cmd(b'+').matches(&cmd("+", true)));
    assert!(Shortcut::cmd(b',').matches(&ctrl(",", false)));
    // An arrow key is not a letter, whatever text it carries.
    assert!(!Shortcut::cmd(b'a').matches(&KeyInput { text: "a", ..KeyInput::new(Key::Left) }.with_modifiers(false, false, false, true)));
}

#[test]
fn the_terminal_leaves_control_to_the_program() {
    let copy = Shortcut::cmd(b'c');
    assert!(copy.matches_with(&cmd("c", false), Primary::Command));
    assert!(!copy.matches_with(&ctrl("\x03", false), Primary::Command), "Control C interrupts");
    assert!(!copy.matches_with(&KeyInput::text("c").with_modifiers(false, true, false, true), Primary::Command));
    assert!(!types_text(&cmd("c", false)) && !types_text(&ctrl("\x03", false)));
}
