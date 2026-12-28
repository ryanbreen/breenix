//! Terminal keyboard encoding: what the entry `xterm-256color` of terminfo says, and for what it
//! does not name, what xterm sends.
use libbui::shortcut::typed;
use libbui::{Key, KeyInput};

/// What a program reads for a key. `application` is the cursor keys' application mode, and `codes` that
/// the number pad's keys send codes where they would type.
pub fn encode(input: &KeyInput<'_>, application: bool, codes: bool) -> Vec<u8> {
    let held = 1 + u8::from(input.shift) + 2 * u8::from(input.alt) + 4 * u8::from(input.ctrl);
    // With Shift, Option, or Control a key has their number as a parameter.
    let cursor = |last: char| match (held, application) {
        (1, true) => format!("\x1bO{last}"),
        (1, false) => format!("\x1b[{last}"),
        _ => format!("\x1b[1;{held}{last}"),
    };
    let numbered = |number: u8| if held == 1 { format!("\x1b[{number}~") } else { format!("\x1b[{number};{held}~") };
    let sequence = match input.key {
        // What xterm sends for the number pad. The 5 without Num Lock is Begin.
        Key::Char if input.text.is_empty() && input.pad.is_some_and(|pad| pad.types == '5') => cursor('E'),
        Key::Char | Key::Enter if codes && input.pad.is_some() => {
            let last = match input.pad.map_or('\r', |pad| pad.types) {
                '\r' => 'M',
                '=' => 'X',
                // From * to 9 they are in the order of ASCII, from j on.
                types => char::from(types as u8 - b'*' + b'j'),
            };
            if held == 1 { format!("\x1bO{last}") } else { format!("\x1bO{held}{last}") }
        }
        Key::Char if input.pad.is_some() => escaped(input, input.text.as_bytes()),
        Key::Up => cursor('A'),
        Key::Down => cursor('B'),
        Key::Right => cursor('C'),
        Key::Left => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => numbered(2),
        Key::Delete => numbered(3),
        Key::PageUp => numbered(5),
        Key::PageDown => numbered(6),
        Key::F(n @ 1..=4) => {
            let last = char::from(b'P' + n - 1);
            if held == 1 { format!("\x1bO{last}") } else { cursor(last) }
        }
        Key::F(n @ 5..=12) => numbered([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n) - 5]),
        Key::F(_) => String::new(),
        Key::Tab if input.shift => "\x1b[Z".into(),
        Key::Tab => escaped(input, b"\t"),
        Key::Backspace => escaped(input, if input.ctrl { b"\x08" } else { b"\x7f" }),
        Key::Enter => escaped(input, b"\r"),
        Key::Escape => escaped(input, b"\x1b"),
        Key::Char | Key::Space => {
            // An input method's text, however long, is not a key's, and has no modifiers.
            let byte = typed(input).filter(|_| input.ctrl && input.text.len() == 1);
            match byte.and_then(|key| if input.text == "?" { Some(0x7f) } else { control(key) }) {
                Some(byte) => escaped(input, &[byte]),
                None => escaped(input, input.text.as_bytes()),
            }
        }
    };
    sequence.into_bytes()
}

/// Option puts ESC before what a key sends (`metaSendsEscape` of xterm), as readline, vim, and
/// emacs expect of a terminal for UTF-8.
fn escaped(input: &KeyInput<'_>, bytes: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if input.alt && !text.is_empty() { text.insert(0, '\x1b'); }
    text
}

/// The control byte of a key, by its unshifted character, as xterm has them. The digits stand for
/// the keys that some keyboards have elsewhere, and Control - for Control _.
fn control(key: u8) -> Option<u8> {
    Some(match key {
        b'a'..=b'z' => key - b'a' + 1,
        b' ' | b'2' => 0,
        b'3' | b'[' => 0x1b,
        b'4' | b'\\' => 0x1c,
        b'5' | b']' => 0x1d,
        b'6' => 0x1e,
        b'7' | b'/' | b'-' => 0x1f,
        b'8' => 0x7f,
        _ => return None,
    })
}
