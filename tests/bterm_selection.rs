#[path = "../userspace/programs/src/bterm/selection.rs"]
mod selection;
use selection::{Geometry, Selection};

fn fixture() -> (libvt::TermEmu, Geometry) {
    let mut vt = libvt::TermEmu::new(6, 3);
    vt.feed(b"abc de\x1b[2;1Hxy    \x1b[3;1Hlast");
    (vt, Geometry { x: 10, y: 20, w: 8, h: 10 })
}

#[test]
fn copy_wide_text_and_malformed_bytes() {
    let mut vt = libvt::TermEmu::new_wide(20, 3);
    vt.feed("日本語.txt\r\nok 🎉 done\r\n".as_bytes());
    vt.feed(b"caf\xe9 \x9b31m");
    let g = Geometry { x: 0, y: 0, w: 1, h: 1 };
    let mut s = Selection::default();
    s.press(0, 0, g, vt.size());
    s.release(19, 2, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("日本語.txt\nok 🎉 done\ncaf� �31m"));
}

#[test]
fn drag_selects_rows_in_either_direction() {
    let (vt, g) = fixture();
    let mut s = Selection::default();
    s.press(18, 20, g, vt.size()); s.release(42, 20, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("bc d"));
    assert!(s.contains(1, 0));
    assert!(!s.contains(0, 0));
    s.press(18, 20, g, vt.size()); s.release(26, 40, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("bc de\nxy\nlas"));
    s.press(26, 40, g, vt.size()); s.release(18, 20, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("bc de\nxy\nlas"));
}

#[test]
fn a_wrapped_line_is_copied_as_one() {
    let mut vt = libvt::TermEmu::new_wide(6, 4);
    vt.feed("ab cd ef gh日\r\nxy".as_bytes());
    let g = Geometry { x: 0, y: 0, w: 1, h: 1 };
    for cols in [6, 5, 9] {
        vt.resize(cols, 4);
        let mut s = Selection::default();
        s.press(0, 0, g, vt.size());
        s.release(8, 3, g, vt.size());
        assert_eq!(s.text(&vt).as_deref().map(str::trim_end), Some("ab cd ef gh日\nxy"), "{cols}");
    }
}

#[test]
fn a_line_that_a_full_screen_program_let_wrap_is_copied_as_one() {
    let vt = {
        let mut vt = libvt::TermEmu::new_wide(6, 4);
        vt.feed(b"\x1b[?1049h\x1b[Hab cd ef gh\x1b[3;1Habcdef\x1b[4;1Hxy");
        vt
    };
    let mut s = Selection::default();
    let g = Geometry { x: 0, y: 0, w: 1, h: 1 };
    s.press(0, 0, g, vt.size());
    s.release(5, 3, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("ab cd ef gh\nabcdef\nxy"));
}

#[test]
fn drag_clamps_and_click_clears() {
    let (vt, g) = fixture();
    let mut s = Selection::default();
    s.press(-100, -100, g, vt.size()); s.release(1000, 1000, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("abc de\nxy\nlast"));
    s.press(10, 20, g, vt.size()); s.release(10, 20, g, vt.size());
    assert_eq!(s.text(&vt), None);
}

#[test]
fn tab_bar_release_preserves_selection_and_grid_drag_can_end_there() {
    let (vt, g) = fixture();
    let mut s = Selection::default();
    s.press(18, 20, g, vt.size());
    s.release(42, 20, g, vt.size());
    let selected = s.text(&vt);
    assert_eq!(selected.as_deref(), Some("bc d"));
    s.release(42, g.y - 1, g, vt.size());
    assert_eq!(s.text(&vt), selected);

    s.press(26, 30, g, vt.size());
    s.release(18, g.y - 1, g, vt.size());
    assert_eq!(s.text(&vt).as_deref(), Some("bc de\nxy"));

    s.press(10, 20, g, vt.size());
    s.release(10, 20, g, vt.size());
    assert_eq!(s.text(&vt), None);
}

#[test]
fn vt_reports_scrolling_even_when_history_is_full() {
    let mut vt = libvt::TermEmu::new(2, 2);
    for _ in 0..1001 { vt.feed(b"x\r\n"); }
    let before = vt.scroll_generation();
    vt.feed(b"x\r\n");
    assert_ne!(vt.scroll_generation(), before);
    let before = vt.scroll_generation();
    vt.feed(b"a");
    assert_eq!(vt.scroll_generation(), before);
}
