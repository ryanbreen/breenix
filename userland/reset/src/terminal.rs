pub use bu_screen::{entry, Entry};
use libbreenix::{termios::get_winsize, types::Fd};

pub fn dimensions() -> Option<(u16, u16)> {
    [1, 2, 0].into_iter().find_map(|n| {
        get_winsize(Fd::from_raw(n))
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
