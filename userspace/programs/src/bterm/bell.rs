//! Which bytes of a program's output ring the bell. A BEL that ends an operating
//! system command, such as a title, rings nothing (ECMA-48, xterm's control
//! sequences). This file does not call breengel or libbreenix.

const BEL: u8 = 0x07;
const CANCEL: u8 = 0x18;
const SUBSTITUTE: u8 = 0x1a;
const ESCAPE: u8 = 0x1b;

#[derive(Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Text,
    Escape,
    /// In a control string, and whether BEL ends it.
    String(bool),
    StringEscape(bool),
}

/// Listens to one tab's output, which may break anywhere.
#[derive(Default)]
pub struct Listener(State);

impl Listener {
    /// Whether `bytes` ring the bell.
    pub fn hear(&mut self, bytes: &[u8]) -> bool {
        let mut rang = false;
        for &byte in bytes {
            self.0 = match (self.0, byte) {
                (State::Text, BEL) => {
                    rang = true;
                    State::Text
                }
                (State::Text, ESCAPE) => State::Escape,
                (State::Text, _) => continue,
                (_, CANCEL | SUBSTITUTE) => State::Text,
                (State::String(true) | State::StringEscape(true), BEL) => State::Text,
                (State::String(command) | State::StringEscape(command), ESCAPE) => State::StringEscape(command),
                (State::String(command), _) => State::String(command),
                // An ESC that begins no ST gives the string up, and begins a sequence.
                (State::Escape | State::StringEscape(_), b']') => State::String(true),
                (State::Escape | State::StringEscape(_), b'P' | b'X' | b'^' | b'_') => State::String(false),
                (State::Escape | State::StringEscape(_), BEL) => {
                    rang = true;
                    State::Escape
                }
                (State::Escape, ESCAPE) => State::Escape,
                (State::Escape | State::StringEscape(_), _) => State::Text,
            };
        }
        rang
    }
}

#[cfg(test)]
mod tests {
    use super::Listener;

    #[test]
    fn a_bell_rings_and_the_end_of_a_title_does_not() {
        let hears = |bytes: &[u8]| Listener::default().hear(bytes);
        assert!(hears(b"a\x07b"));
        assert!(hears(b"\x1b[1m\x07"));
        assert!(!hears(b"plain \x1b[31mred\r\n"));
        assert!(!hears(b"\x1b]0;a title\x07text"));
        assert!(!hears(b"\x1b]0;a title\x1b\\text"));
        assert!(hears(b"\x1b]0;a title\x07\x07"));
        // BEL is one more byte of a device control string.
        assert!(!hears(b"\x1bPq\x07"));
        assert!(hears(b"\x1bPq\x1b\\\x07"));
        // A title without an end does not keep the bell quiet for good.
        assert!(hears(b"\x1b]0;a title\x1b[m\x07"));
        assert!(hears(b"\x1b]0;a title\x18\x07"));
    }

    #[test]
    fn output_may_break_anywhere() {
        let mut listener = Listener::default();
        let heard: Vec<bool> = b"\x1b]2;t\x07\x07".iter().map(|&byte| listener.hear(&[byte])).collect();
        assert_eq!(heard, [false, false, false, false, false, false, true]);
    }
}
