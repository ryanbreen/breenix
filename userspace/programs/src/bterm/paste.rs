//! What a program in the terminal gets for a paste.

use std::borrow::Cow;

/// `text` as keys: a line ends with Return, whichever way it ended before, and other
/// control characters go, so that no text can end the marks of a paste early or send
/// keys. The marks are for a program that asked for them, so that a shell shows the
/// lines and does not run them.
pub fn keys(text: &[u8], marked: bool) -> Vec<u8> {
    let text: Cow<str> = String::from_utf8_lossy(text);
    let mut keys = Vec::with_capacity(text.len() + 12);
    if marked {
        keys.extend_from_slice(b"\x1b[200~");
    }
    let mut last = '\0';
    for c in text.chars() {
        match c {
            '\n' if last == '\r' => {}
            '\n' | '\r' => keys.push(b'\r'),
            '\t' => keys.push(b'\t'),
            c if c.is_control() => {}
            c => keys.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
        last = c;
    }
    if marked {
        keys.extend_from_slice(b"\x1b[201~");
    }
    keys
}
