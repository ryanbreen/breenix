//! Decode the line editor's key presses from terminal input bytes.
//!
//! Cursor keys arrive as CSI (ESC [ A) in normal mode and as SS3 (ESC O A)
//! after an application turns on application cursor keys (DECCKM), which
//! bterm, xterm and the Mac terminals honour. Both spellings are accepted.

/// Result of reading a single key press from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A printable ASCII character or a non-ASCII byte
    Char(u8),
    /// Enter / Return
    Enter,
    /// Backspace (0x7F or 0x08)
    Backspace,
    /// Up arrow (ESC [ A or ESC O A)
    Up,
    /// Down arrow (ESC [ B or ESC O B)
    Down,
    /// Left arrow (ESC [ D or ESC O D)
    Left,
    /// Right arrow (ESC [ C or ESC O C)
    Right,
    /// Home key (ESC [ H, ESC O H, ESC [ 1 ~ or ESC [ 7 ~)
    Home,
    /// End key (ESC [ F, ESC O F, ESC [ 4 ~ or ESC [ 8 ~)
    End,
    /// Delete key (ESC [ 3 ~)
    Delete,
    /// Ctrl+A - move to start of line
    CtrlA,
    /// Ctrl+C - cancel current line
    CtrlC,
    /// Ctrl+D - EOF on empty line
    CtrlD,
    /// Ctrl+E - move to end of line
    CtrlE,
    /// Ctrl+K - kill to end of line
    CtrlK,
    /// Ctrl+U - kill to start of line
    CtrlU,
    /// Ctrl+W - delete word before cursor
    CtrlW,
    /// Tab key - trigger completion
    Tab,
    /// End of file (read returned 0 bytes)
    Eof,
    /// Unknown or unhandled key, including a whole unrecognised sequence
    Unknown,
}

/// The longest CSI parameter and intermediate run read before giving up.
const CSI_LIMIT: usize = 16;

/// Read one key press, pulling bytes from `next` until the key is complete.
/// `next` gives an empty result at end of input.
pub fn decode(next: &mut impl FnMut() -> Option<u8>) -> Key {
    let Some(byte) = next() else {
        return Key::Eof;
    };
    match byte {
        0x01 => Key::CtrlA,
        0x03 => Key::CtrlC,
        0x04 => Key::CtrlD,
        0x05 => Key::CtrlE,
        0x09 => Key::Tab,
        0x0B => Key::CtrlK,
        0x15 => Key::CtrlU,
        0x17 => Key::CtrlW,
        b'\r' | b'\n' => Key::Enter,
        0x7F | 0x08 => Key::Backspace,
        0x1B => escape(next),
        // Printable ASCII or a byte of a filename
        0x20..=0x7E | 0x80..=0xff => Key::Char(byte),
        _ => Key::Unknown,
    }
}

/// Decode the rest of a sequence after ESC.
fn escape(next: &mut impl FnMut() -> Option<u8>) -> Key {
    match next() {
        Some(b'[') => csi(next),
        Some(b'O') => match next() {
            Some(last) => cursor(last),
            None => Key::Unknown,
        },
        _ => Key::Unknown,
    }
}

/// Decode a control sequence (ECMA-48 CSI): parameter and intermediate bytes
/// (0x20-0x3F) up to one final byte (0x40-0x7E). The whole sequence is
/// consumed even when it is not a key the editor knows, so no byte of it is
/// inserted into the line.
fn csi(next: &mut impl FnMut() -> Option<u8>) -> Key {
    let mut params = Vec::new();
    loop {
        match next() {
            Some(last @ 0x40..=0x7E) => {
                return match (last, params.as_slice()) {
                    (b'~', [b'1'] | [b'7']) => Key::Home,
                    (b'~', [b'3']) => Key::Delete,
                    (b'~', [b'4'] | [b'8']) => Key::End,
                    (b'~', _) => Key::Unknown,
                    // ESC [ 1 ; 2 A and the like are modified cursor keys.
                    _ => cursor(last),
                };
            }
            Some(byte @ 0x20..=0x3F) if params.len() < CSI_LIMIT => params.push(byte),
            _ => return Key::Unknown,
        }
    }
}

fn cursor(last: u8) -> Key {
    match last {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        _ => Key::Unknown,
    }
}
