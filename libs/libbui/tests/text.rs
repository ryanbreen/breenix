//! Text in the user's font: shortening, and a font change reaching what is already laid out.
use libbui::{
    shortcut::Shortcut,
    text,
    widget::{
        dialog::{Dialog, Kind},
        file_browser::{Choose, Entry, FileBrowser, FolderSource, Held},
        menu_bar::{Menu, MenuBar, MenuItem},
        Widget,
    },
    InputState, KeyInput, Rect, Theme,
};
use libgfx::ttf_font::{CachedFont, Font};

fn poppins() -> CachedFont {
    let bytes = include_bytes!("../../../fonts/Poppins-Regular.ttf");
    CachedFont::with_default_cache(Font::parse(bytes).unwrap())
}

/// The width of the first menu's heading, as laid out.
fn heading_width(bar: &MenuBar, theme: &Theme) -> i64 {
    let nodes = bar.tree_nodes("menu", None, Rect::new(0, 0, 400, 300), theme);
    nodes.iter().find(|n| n.key == "menu/0").expect("the first menu").bounds[2]
}

/// A folder holding one file.
#[derive(Default)]
struct OneFile {
    asked: Vec<Vec<u8>>,
}

impl FolderSource for OneFile {
    fn request(&mut self, path: &[u8]) {
        self.asked.push(path.to_vec());
    }
    fn poll(&mut self) -> Option<(Vec<u8>, Result<Vec<Entry>, Vec<u8>>)> {
        self.asked.pop().map(|p| (p, Ok(vec![Entry::file(b"a", 1)])))
    }
}

/// As many letters as nearly fill a field `width` wide: they fit now, and not in type a
/// quarter larger.
fn nearly_fill(width: i32, theme: &Theme) -> String {
    let mut s = String::new();
    while text::text_width(s.as_bytes(), theme) < (width - 8) * 9 / 10 {
        s.push('n');
    }
    s
}

/// A larger font leaves an open field's box where it was, so the field must scroll to keep the
/// caret in it.
fn open_fields_keep_the_caret_in_view(theme: &Theme) {
    let window = Rect::new(0, 0, 800, 600);
    let mut dialog = Dialog::new("New Folder", "").field("Name", "", 255).button(1, "Create", Kind::Default).open(window, theme);
    let place = dialog.focused_field_mut().unwrap().rect;
    for c in nearly_fill(place.w, theme).split_inclusive(|_| true) {
        dialog.key(&KeyInput::text(c));
    }
    assert_eq!(dialog.focused_field_mut().unwrap().scroll_offset(), 0, "the name fits at first");

    // Go To, and a rename in its row.
    let browser = |renaming: bool| {
        let mut b = FileBrowser::new(window, Vec::new(), b"/", b"/", Choose::One, theme);
        b.exchange(&mut OneFile::default());
        if renaming { b.begin_rename(b"/a") } else { b.open_go_to() }
        let field = field_of(&b, theme).0;
        for c in nearly_fill(field.w, theme).split_inclusive(|_| true) {
            b.key(&KeyInput::text(c));
        }
        b
    };
    let mut browsers = [browser(false), browser(true)];

    text::set_font(None, 17.5);
    dialog.layout(window);
    let field = dialog.focused_field_mut().unwrap();
    assert_eq!(field.rect.w, place.w, "the box keeps its width");
    assert!(field.cursor_x() < field.rect.right() - 4, "the caret is at {} in {:?}", field.cursor_x(), field.rect);

    for b in &mut browsers {
        b.set_rect(window, theme);
        // A press at the field's left edge puts the caret before the first character in view,
        // which is no longer the text's first.
        let (r, _) = field_of(b, theme);
        let press = InputState::from_raw(r.x + 4, r.y + r.h / 2, 1, 0, 0);
        b.pointer(&press, Held::default());
        b.key(&KeyInput::text("X"));
        let text = field_of(b, theme).1;
        assert!(text.contains('X') && !text.starts_with('X'), "the field did not scroll: {text}");
    }

    // Back at the first size the text fits again, so its start is in view.
    text::set_font(None, 14.0);
    dialog.layout(window);
    assert_eq!(dialog.focused_field_mut().unwrap().scroll_offset(), 0, "the name's start stayed hidden");
    for b in &mut browsers {
        b.set_rect(window, theme);
        let (r, _) = field_of(b, theme);
        b.pointer(&InputState::from_raw(r.x + 4, r.y + r.h / 2, 1, 0, 0), Held::default());
        b.key(&KeyInput::text("Y"));
        let text = field_of(b, theme).1;
        assert!(text.starts_with('Y'), "the text's start stayed hidden: {text}");
    }
}

/// The browser's open field: its box and its text.
fn field_of(b: &FileBrowser, theme: &Theme) -> (Rect, String) {
    let nodes = b.tree_nodes("browser", None, Rect::new(0, 0, 800, 600), theme);
    let n = nodes.iter().find(|n| n.role == libbui::tree::Role::Textfield).expect("an open field");
    let [x, y, w, h] = n.bounds.map(|v| v as i32);
    (Rect::new(x, y, w, h), n.value.as_str().unwrap().into())
}

// The font is the process's, so what changes it is one test.
#[test]
fn text_is_shortened_at_a_character_and_follows_the_users_font() {
    // A look may draw in the bitmap font, which the user's font does not replace.
    let theme = &Theme { use_bitmap_font: false, ..*Theme::active() };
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
    };
    check();
    // Narrow letters, whose widths differ most from font to font.
    let narrow = || text::text_width_at(&[b'i'; 40], size, theme);
    let pinned = narrow();

    let menus = vec![Menu { label: b"Session", items: vec![MenuItem::new(b"Quit", 1, Shortcut::cmd(b'Q'))] }];
    let mut bar = MenuBar::new(Rect::new(0, 0, 400, 22), menus);
    bar.layout(theme);
    let before = heading_width(&bar, theme);
    // Poppins has no arrow, which is then the pinned font's at the same size.
    let arrow = text::text_width_at("\u{2192}".as_bytes(), size, theme);

    text::set_font(Some(poppins()), 14.0);
    check();
    assert_ne!(narrow(), pinned, "text still draws in the pinned font");
    assert_eq!(text::text_width_at("\u{2192}".as_bytes(), size, theme), arrow);
    text::set_font(Some(poppins()), 17.5);
    bar.layout(theme);
    assert!(heading_width(&bar, theme) > before, "a larger size widens the menu bar's heading");

    text::set_font(None, 14.0);
    bar.layout(theme);
    assert_eq!(heading_width(&bar, theme), before);

    open_fields_keep_the_caret_in_view(theme);
}
