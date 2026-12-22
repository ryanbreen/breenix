use libbui::theme::Hue;
use libbui::widget::group::{avatar_hue, initials, row_rect};
use libbui::Rect;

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
