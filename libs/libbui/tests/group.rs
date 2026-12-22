use libbui::theme::Hue;
use libbui::widget::group::{avatar_hue, focus_ring, focus_ring_reads, initials, row_rect};
use libbui::{Rect, Theme};

/// Initials take the first letters of a full name's first two words, upper-cased, and fall
/// back to the login's first letter when the full name has no letters.
#[test]
fn initials_come_from_the_full_name_or_the_login() {
    assert_eq!(initials("Sam Q", "sam"), "SQ");
    assert_eq!(initials("users suite fixture", "fa"), "US");
    assert_eq!(initials("Ann", "ann"), "A");
    assert_eq!(initials("", "ua"), "U");
    assert_eq!(initials("  --  ", "odd"), "O");
    assert_eq!(initials("", ""), "");
    // DEV-635(2)(f): a letter whose upper case is longer ("ß" is "SS", "ﬃ" is "FFI") still
    // leaves two initials at most, from the full name and from the login.
    assert_eq!(initials("A ßeta C", "a"), "AS");
    assert_eq!(initials("ﬃon", "x"), "FF");
    assert_eq!(initials("", "ﬃx"), "FF");
}

/// An account keeps its avatar's colour, 40 accounts spread over at least six colours, and
/// graphite stays for things that are not people. Rows stack end to end.
#[test]
fn avatars_keep_their_colour_and_rows_stack() {
    let names: Vec<String> = (0..40).map(|i| format!("user{i}")).collect();
    let hues: Vec<Hue> = names.iter().map(|n| avatar_hue(n.as_bytes())).collect();
    assert_eq!(hues, names.iter().map(|n| avatar_hue(n.as_bytes())).collect::<Vec<_>>());
    assert!(!hues.contains(&Hue::Graphite));
    let distinct = Hue::ALL.iter().filter(|h| hues.contains(h)).count();
    assert!(distinct >= 6, "40 names took {distinct} colours");
    let card = Rect { x: 10, y: 20, w: 300, h: 104 };
    let row = row_rect(&card, &[40, 32, 32], 2);
    assert_eq!((row.x, row.y, row.w, row.h), (10, 92, 300, 32));
}

/// Ruling DEV-635(2)(e): under each look, the focus ring reads round the four fills controls
/// take (accent, widget, panel, and group), the accent's included (the product's look makes the
/// accent its focus colour), on the two backdrops controls sit on.
#[test]
fn the_focus_ring_reads_on_every_fill() {
    let looks = [("current", Theme::current()), ("fixture", Theme::fixture()), ("alt", Theme::alt())]; // look-guard:ok: every look's ring must read
    for (name, t) in looks {
        let ring = focus_ring(&t);
        for fill in [t.accent, t.widget_bg, t.panel_bg, t.group.back] {
            for backdrop in [t.panel_bg, t.group.back] {
                assert!(focus_ring_reads(ring, fill, backdrop), "{name}: {ring:?} on {fill:?} over {backdrop:?}");
            }
        }
    }
}
