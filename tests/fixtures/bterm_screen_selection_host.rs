#![allow(dead_code)]
mod paint {
    #[derive(Default)] pub struct Paint;
    impl Paint { pub fn invalidate(&mut self) {} }
}
#[path = "SELECTION_PATH"] mod selection;
use paint::Paint;
use selection::Selection;
// TERMINAL_CODE

fn select(term: &mut TermEmu) {
    let geometry = selection::Geometry { x: 0, y: 0, w: 1, h: 1 };
    term.selection.press(0, 0, geometry, term.vt.size());
    term.selection.release(2, 0, geometry, term.vt.size());
    assert!(term.selection.bounds().is_some());
}

#[test]
fn replacement_clears_selection() {
    for sequence in [&b"\x1b[2J"[..], &b"\x1b[H\x1b[J"[..], &b"\x1b[?1049h"[..]] {
        let mut term = TermEmu::new(10, 4);
        select(&mut term);
        term.feed(sequence);
        assert!(term.selection.bounds().is_none(), "selection survived {sequence:?}");
    }
}

/// Six rows in a screen of four, so that two are history.
fn with_history() -> TermEmu {
    let mut term = TermEmu::new(10, 4);
    term.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix");
    term
}

#[test]
fn erasing_the_history_keeps_a_selection_on_the_screen() {
    let mut term = with_history();
    select(&mut term);
    term.feed(b"\x1b[3J");
    assert_eq!(term.selection.text(&term.vt).as_deref(), Some("thr"));
}

#[test]
fn erasing_the_history_clears_a_selection_that_reaches_into_it() {
    let geometry = selection::Geometry { x: 0, y: 0, w: 1, h: 1 };
    for (last_row, text) in [(0, "one"), (3, "one\ntwo\nthree\nfou")] {
        let mut term = with_history();
        term.scroll(2);
        term.selection.press(0, 0, geometry, term.vt.size());
        term.selection.release(2, last_row, geometry, term.vt.size());
        assert_eq!(term.selection.text(&term.vt).as_deref(), Some(text));
        term.feed(b"\x1b[3J");
        assert!(term.selection.bounds().is_none(), "{text:?} is still selected");
    }
}

#[test]
fn leaving_alternate_screen_clears_selection() {
    let mut term = TermEmu::new(10, 4);
    term.feed(b"\x1b[?1049h");
    select(&mut term);
    term.feed(b"\x1b[?1049l");
    assert!(term.selection.bounds().is_none());
}

#[test]
fn ordinary_updates_keep_selection() {
    for sequence in [&b"text"[..], &b"\x1b[K"[..], &b"\x1b[2;1H\x1b[J"[..]] {
        let mut term = TermEmu::new(10, 4);
        select(&mut term);
        term.feed(sequence);
        assert!(term.selection.bounds().is_some(), "selection lost for {sequence:?}");
    }
}
