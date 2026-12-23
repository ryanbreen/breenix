//! BreenGL §15: scalar editing and focus traversal with literal expectations.
use libbui::focus::FocusChain;
use libbui::widget::text_field::TextField;
use libbui::{Key, KeyInput, Rect};

fn field(max: usize) -> TextField {
    let mut f = TextField::new(Rect::new(0, 0, 40, 20), max);
    f.set_focused(true);
    f
}
#[test]
fn unicode_selection_replacement_and_whole_paste_limit() {
    let mut f = field(5);
    assert!(f.insert_str("aé🦀中"));
    assert_eq!(f.cursor(), 4);
    f.key(&KeyInput::new(Key::Left));
    f.key(&KeyInput {
        shift: true,
        ..KeyInput::new(Key::Left)
    });
    assert_eq!(f.selection(), Some((2, 3)));
    assert_eq!(f.selected_text(), "🦀");
    assert!(!f.insert_str("XYZ"));
    assert_eq!(f.text(), "aé🦀中");
    assert_eq!(f.selection(), Some((2, 3)));
    assert!(f.insert_str("XY"));
    assert_eq!(f.text(), "aéXY中");
    assert_eq!(f.cursor(), 4);
    f.key(&KeyInput::new(Key::Delete));
    f.key(&KeyInput::new(Key::Backspace));
    assert_eq!(f.text(), "aéX");
    assert_eq!(f.cursor(), 3);
    f.key(&KeyInput::new(Key::Home));
    f.key(&KeyInput::new(Key::Delete));
    assert_eq!(f.text(), "éX");
    assert_eq!(f.cursor(), 0);
}
#[test]
fn arrows_collapse_selection_and_cursor_scrolls_both_ways() {
    let mut f = field(100);
    f.insert_str("abcdefghijk");
    assert!(f.scroll_offset() > 0);
    assert!(f.cursor_x() < 40);
    f.key(&KeyInput {
        shift: true,
        ..KeyInput::new(Key::Home)
    });
    assert_eq!(f.selected_text(), "abcdefghijk");
    f.key(&KeyInput::new(Key::Right));
    assert_eq!(f.cursor(), 11);
    assert_eq!(f.selection(), None);
    f.key(&KeyInput::new(Key::Home));
    assert_eq!(f.scroll_offset(), 0);
}
#[test]
fn focus_wraps_skips_disabled_and_handles_no_enabled_entries() {
    let mut f = FocusChain::new();
    for i in 0..3 {
        f.add(Rect::new(i * 20, 0, 15, 20));
    }
    f.set_enabled(1, false);
    let tab = KeyInput::new(Key::Tab);
    assert_eq!(f.key(&tab), Some(0));
    assert_eq!(f.key(&tab), Some(2));
    assert_eq!(f.key(&tab), Some(0));
    assert_eq!(f.key(&KeyInput { shift: true, ..tab }), Some(2));
    f.set_enabled(0, false);
    f.set_enabled(2, false);
    assert_eq!(f.key(&tab), None);
}
#[test]
fn caret_and_clicks_follow_the_font_the_field_is_drawn_with() {
    // The alternate look draws with the bitmap font; the field once placed the caret and mapped
    // clicks by the product's font whatever the look.
    let alt = libbui::Theme::alt();
    let mut f = TextField::new(Rect::new(0, 0, 200, 24), 30);
    f.set_theme(&alt);
    f.set_focused(true);
    let left = f.cursor_x();
    assert!(f.insert_str("iiii"));
    let width = |text: &str| libbui::text::text_width(text.as_bytes(), &alt);
    assert_eq!(f.cursor_x() - left, width("iiii"));
    // A click just past the second glyph puts the caret after it.
    let x = left + width("ii") + 1;
    f.update(&libbui::InputState { mouse_x: x, mouse_y: 10, mouse_down: true, mouse_pressed: true, mouse_released: false, time_ms: 1 });
    assert_eq!(f.cursor(), 2);
}
#[test]
fn mac_line_and_word_keys_and_undo_by_typing_run() {
    // A navigation key with Shift, Option, and Command.
    let with = |key: Key, shift: bool, alt: bool, logo: bool| KeyInput::new(key).with_modifiers(shift, false, alt, logo);
    let typed = |text: &'static str| KeyInput::text(text);
    let mut f = field(100);
    for ch in ["o", "p", "e", "n", " "] {
        f.key(&typed(ch));
    }
    f.insert_str("my-file.txt");
    // Holding Command types no letter.
    f.key(&typed("q").with_modifiers(false, false, false, true));
    assert_eq!(f.text(), "open my-file.txt");
    // Option Left stops at word starts; Command Left and Right go to the ends.
    f.key(&with(Key::Left, false, true, false));
    assert_eq!(f.cursor(), 13);
    f.key(&with(Key::Left, false, true, false));
    f.key(&with(Key::Left, false, true, false));
    assert_eq!(f.cursor(), 5);
    f.key(&with(Key::Right, true, false, true));
    assert_eq!(f.selected_text(), "my-file.txt");
    f.key(&with(Key::Left, false, false, true));
    assert_eq!((f.cursor(), f.selection()), (0, None));
    // Option Backspace deletes a word; Command Backspace deletes to the start.
    f.key(&with(Key::End, false, false, false));
    f.key(&with(Key::Backspace, false, true, false));
    assert_eq!(f.text(), "open my-file.");
    f.key(&with(Key::Left, false, true, false));
    f.key(&with(Key::Backspace, false, false, true));
    assert_eq!(f.text(), "file.");
    // Command Z takes back one edit at a time; the typed run "open " was one edit.
    let undo = typed("z").with_modifiers(false, false, false, true);
    let redo = typed("Z").with_modifiers(true, false, false, true);
    f.key(&undo);
    assert_eq!(f.text(), "open my-file.");
    f.key(&undo);
    assert_eq!(f.text(), "open my-file.txt");
    f.key(&undo);
    assert_eq!(f.text(), "", "inserted text is not an edit of its own; typing was one step");
    // Command Shift Z redoes; Control Z (its control byte) undoes as Command Z does.
    f.key(&redo);
    assert_eq!(f.text(), "open my-file.txt");
    f.key(&typed("a").with_modifiers(false, false, false, true));
    assert_eq!(f.selected_text(), "open my-file.txt");
    f.key(&typed("\x1a").with_modifiers(false, true, false, false));
    assert_eq!(f.text(), "");
}
