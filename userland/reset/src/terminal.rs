//! The image has no external database. Keep the native terminal descriptions
//! here, alongside the modes used for terminal initialization.
use libbreenix::{termios::get_winsize, types::Fd};

pub struct Entry {
    pub name: &'static str,
    pub colors: u16,
    pub rows: u16,
    pub init: &'static [u8],
}
pub fn entry(term: &str) -> Option<Entry> {
    let (name, colors) = match term {
        "breenix" => ("Breenix console", 256),
        "xterm-256color" => ("xterm with 256 colors", 256),
        "xterm" | "xterm-color" => ("xterm terminal emulator (X Window System)", 8),
        "screen" | "tmux" => ("VT 100/ANSI X3.64 virtual terminal", 8),
        "screen-256color" | "tmux-256color" => {
            ("VT 100/ANSI X3.64 virtual terminal with 256 colors", 256)
        }
        "linux" => ("Linux console", 8),
        "ansi" => ("ansi/pc-term compatible with color", 8),
        "vt100" => ("DEC VT100 (w/advanced video)", 0),
        "dumb" => ("80-column dumb tty", 0),
        _ => return None,
    };
    Some(Entry {
        name,
        colors,
        rows: if term == "linux" { 25 } else { 24 },
        init: if term == "dumb" {
            b""
        } else {
            b"\x1b(B\x1b[m\x1b[?25h"
        },
    })
}

pub fn dimensions() -> Option<(u16, u16)> {
    [1, 2, 0].into_iter().find_map(|n| {
        get_winsize(Fd::from_raw(n))
            .ok()
            .map(|ws| (ws.ws_col, ws.ws_row))
    })
}
