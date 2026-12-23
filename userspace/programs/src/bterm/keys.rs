//! Terminal keyboard encoding, following xterm's PC-style function keys.
use libbui::shortcut::typed;
use libbui::{Key, KeyInput};

/// What a program reads for a key. `application` is the cursor keys' application mode.
pub fn encode(input: &KeyInput<'_>, application: bool) -> Vec<u8> {
    let cursor = |last: u8| vec![0x1b, if application { b'O' } else { b'[' }, last];
    let sequence: &[u8] = match input.key {
        Key::Up => return cursor(b'A'),
        Key::Down => return cursor(b'B'),
        Key::Right => return cursor(b'C'),
        Key::Left => return cursor(b'D'),
        Key::Home => return cursor(b'H'),
        Key::End => return cursor(b'F'),
        Key::Delete => b"\x1b[3~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        Key::F(n) => match n {
            1 => b"\x1bOP",
            2 => b"\x1bOQ",
            3 => b"\x1bOR",
            4 => b"\x1bOS",
            _ => b"",
        },
        Key::Backspace => b"\x7f",
        Key::Enter => b"\r",
        Key::Tab => b"\t",
        Key::Escape => b"\x1b",
        Key::Char | Key::Space => {
            if let Some(letter @ b'a'..=b'z') = typed(input).filter(|_| input.ctrl && input.text.len() == 1) {
                return vec![letter - b'a' + 1];
            }
            input.text.as_bytes()
        }
    };
    sequence.to_vec()
}
