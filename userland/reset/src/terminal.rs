pub use bu_screen::{entry, Entry};
use std::{io, os::fd::AsFd};

pub fn dimensions() -> Option<(u16, u16)> {
    [
        io::stdout().as_fd(),
        io::stderr().as_fd(),
        io::stdin().as_fd(),
    ]
    .into_iter()
    .find_map(|fd| {
        bu_sys::terminal::window_size(fd)
            .ok()
            .map(|ws| (ws.ws_col, ws.ws_row))
    })
}
#[test]
fn graphical_and_xterm_variants() {
    assert_eq!(entry("bterm").unwrap().colors, 256);
    assert_eq!(
        entry("xterm-direct").unwrap().colors,
        entry("xterm").unwrap().colors
    );
}
