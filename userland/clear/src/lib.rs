/// Breenix's display erase and optional scrollback erase.
pub fn sequence(keep_scrollback: bool) -> &'static [u8] {
    if keep_scrollback {
        b"\x1b[H\x1b[2J"
    } else {
        b"\x1b[H\x1b[2J\x1b[3J"
    }
}
