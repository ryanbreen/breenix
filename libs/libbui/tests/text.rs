//! Text in the user's font: shortening, and a font change reaching what is already laid out.
use libbui::{
    shortcut::Shortcut,
    text,
    widget::{menu_bar::{Menu, MenuBar, MenuItem}, Widget},
    Rect, Theme,
};
use libgfx::ttf_font::{CachedFont, Font};

fn poppins() -> CachedFont {
    let bytes = include_bytes!("../../../fonts/Poppins-Regular.ttf");
    CachedFont::with_default_cache(Font::parse(bytes).unwrap())
}

/// The widths of a menu heading and of its open-ended panel's widest text, as laid out.
fn heading_width(bar: &MenuBar, theme: &Theme) -> i64 {
    let nodes = bar.tree_nodes("menu", None, Rect::new(0, 0, 400, 300), theme);
    nodes.iter().find(|n| n.key == "menu/0").expect("the first menu").bounds[2]
}

// The font is the process's, so what changes it is one test.
#[test]
fn text_is_shortened_at_a_character_and_follows_the_users_font() {
    let theme = Theme::active();
    let size = theme.text.body;
    let words = "Cr\u{e8}me br\u{fb}l\u{e9}e \u{2192} \u{65e5}\u{672c}";
    let check = || {
        let whole = text::text_width_at(words.as_bytes(), size, theme);
        assert_eq!(text::fit(words, whole, size, theme), words);
        for width in 0..whole {
            let short = text::fit(words, width, size, theme);
            assert!(text::text_width_at(short.as_bytes(), size, theme) <= width, "{short:?} in {width}");
            if let Some(kept) = short.strip_suffix('\u{2026}') {
                assert!(words.starts_with(kept), "{short:?} is not the start of the text");
            } else {
                assert!(short.is_empty(), "{short:?} was cut without a mark");
            }
        }
        whole
    };
    let pinned = check();

    let menus = vec![Menu { label: b"Session", items: vec![MenuItem::new(b"Quit", 1, Shortcut::cmd(b'Q'))] }];
    let mut bar = MenuBar::new(Rect::new(0, 0, 400, 22), menus);
    bar.layout(theme);
    let before = heading_width(&bar, theme);
    // Poppins has no arrow, which is then the pinned font's at the same size.
    let arrow = text::text_width_at("\u{2192}".as_bytes(), size, theme);

    text::set_font(Some(poppins()), 14.0);
    assert_ne!(check(), pinned);
    assert_eq!(text::text_width_at("\u{2192}".as_bytes(), size, theme), arrow);
    bar.layout(theme);
    let same_size = heading_width(&bar, theme);
    assert_ne!(same_size, before, "the menu bar still measures the pinned font");
    text::set_font(Some(poppins()), 17.5);
    bar.layout(theme);
    assert!(heading_width(&bar, theme) > same_size, "a larger size widens the menu bar's heading");

    text::set_font(None, 14.0);
    bar.layout(theme);
    assert_eq!(heading_width(&bar, theme), before);
}
