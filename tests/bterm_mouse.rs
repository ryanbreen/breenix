//! What a program in Terminal hears of the mouse's buttons.
#[path = "../userspace/programs/src/bterm/mouse.rs"]
mod mouse;
#[path = "../userspace/programs/src/bterm/selection.rs"]
#[allow(dead_code)]
mod selection;

use mouse::{Mouse, LEFT, MIDDLE, RIGHT};

/// A program that asked for buttons and drags, and what `act` makes it read.
fn heard(act: impl FnOnce(&mut Mouse, &mut libvt::TermEmu)) -> String {
    let (mut mouse, mut vt) = (Mouse::default(), libvt::TermEmu::new_wide(20, 8));
    vt.feed(b"\x1b[?1002;1006h");
    act(&mut mouse, &mut vt);
    assert!(!mouse.holds_any());
    String::from_utf8(vt.replies.drain(..).collect()).unwrap()
}

#[test]
fn each_button_that_went_down_comes_up() {
    let reports = heard(|mouse, vt| {
        mouse.button(vt, LEFT, true, 0, (1, 1));
        mouse.button(vt, RIGHT, true, 0, (1, 1));
        mouse.button(vt, RIGHT, false, 0, (1, 1));
        assert!(mouse.holds(LEFT) && !mouse.holds(RIGHT));
        mouse.moved(vt, 0, (2, 1));
        mouse.button(vt, LEFT, false, 16, (2, 1));
        // Without a button, this program does not hear of a move.
        mouse.moved(vt, 0, (3, 1));
    });
    assert_eq!(reports, "\x1b[<0;2;2M\x1b[<2;2;2M\x1b[<2;2;2m\x1b[<32;3;2M\x1b[<16;3;2m");
}

/// Another tab is selected while the buttons are down.
#[test]
fn buttons_come_up_when_the_program_loses_the_mouse() {
    let reports = heard(|mouse, vt| {
        mouse.button(vt, MIDDLE, true, 0, (1, 1));
        mouse.button(vt, LEFT, true, 0, (1, 1));
        mouse.moved(vt, 0, (4, 2));
        assert!(mouse.let_go(vt));
        assert!(!mouse.let_go(vt));
    });
    assert_eq!(reports, "\x1b[<1;2;2M\x1b[<0;2;2M\x1b[<32;5;3M\x1b[<0;5;3m\x1b[<1;5;3m");
}
