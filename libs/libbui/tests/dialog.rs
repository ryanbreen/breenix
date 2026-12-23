//! The dialog's answers and keys (ruling DEV-650 (2), (3)).
use libbui::widget::dialog::{unsaved, Column, Dialog, DialogEvent};
use libbui::{InputState, Key, KeyInput, Rect, Theme};

fn open() -> Dialog {
    Dialog::unsaved_changes(Some("drawing.png"), "drawing").open(Rect::new(0, 0, 800, 600), Theme::active())
}

fn ctrl(text: &str) -> KeyInput<'_> {
    let mut k = KeyInput::text(text);
    k.ctrl = true;
    k
}

/// Return saves, Escape cancels, Command D (not D or Command S) answers Don't Save, Tab and Shift
/// Tab walk the buttons from the default, and Space presses the one with the focus.
#[test]
fn unsaved_changes_answers_by_keyboard() {
    let mut d = open();
    assert_eq!(d.title(), "Save changes to \u{201c}drawing.png\u{201d}?");
    assert_eq!(Dialog::unsaved_changes(None, "drawing").title(), "Save this drawing?");
    assert_eq!(d.focused_button(), Some(unsaved::SAVE));
    assert_eq!(d.key(&KeyInput::new(Key::Enter)), DialogEvent::Chose(unsaved::SAVE));
    assert_eq!(d.key(&KeyInput::new(Key::Escape)), DialogEvent::Chose(unsaved::CANCEL));
    assert_eq!(d.key(&ctrl("\u{4}")), DialogEvent::Chose(unsaved::DONT_SAVE));
    assert_eq!(d.key(&ctrl("d")), DialogEvent::Chose(unsaved::DONT_SAVE));
    let command_d = KeyInput::text("d").with_modifiers(false, false, false, true);
    assert_eq!(d.key(&command_d), DialogEvent::Chose(unsaved::DONT_SAVE));
    assert_eq!(d.key(&KeyInput::text("d")), DialogEvent::None);
    assert_eq!(d.key(&ctrl("s")), DialogEvent::None);

    d.key(&KeyInput::new(Key::Tab));
    assert_eq!(d.focused_button(), Some(unsaved::DONT_SAVE), "Tab wraps from the last button to the first");
    assert_eq!(d.key(&KeyInput::new(Key::Space)), DialogEvent::Chose(unsaved::DONT_SAVE));
    // Return still presses the default, whichever button has the focus.
    assert_eq!(d.key(&KeyInput::new(Key::Enter)), DialogEvent::Chose(unsaved::SAVE));
    let mut back = KeyInput::new(Key::Tab);
    back.shift = true;
    d.key(&back);
    assert_eq!(d.focused_button(), Some(unsaved::SAVE));
    d.key(&back);
    assert_eq!(d.key(&KeyInput::new(Key::Space)), DialogEvent::Chose(unsaved::CANCEL));
}

/// The buttons sit at the panel's right in the order Don't Save, Cancel, Save; a click answers
/// only when it is released over the button it pressed, and a field takes typed text, not
/// Space or the shortcut.
#[test]
fn buttons_answer_on_release_and_fields_keep_their_keys() {
    let mut d = open();
    let rects: Vec<Rect> = [unsaved::DONT_SAVE, unsaved::CANCEL, unsaved::SAVE].iter().map(|id| d.button_rect(*id).unwrap()).collect();
    assert!(rects[0].right() < rects[1].x && rects[1].right() < rects[2].x);
    let p = d.panel();
    assert_eq!(p.right() - rects[2].right(), Theme::active().dialog.pad);
    assert!(p.w <= Theme::active().dialog.width);

    let at = |r: Rect, buttons, prev| InputState::from_raw(r.center_x(), r.center_y(), buttons, prev, 0);
    assert_eq!(d.update(&at(rects[1], 1, 0)), DialogEvent::None);
    assert_eq!(d.update(&InputState::from_raw(p.x - 5, p.y - 5, 0, 1, 0)), DialogEvent::None, "released away from Cancel");
    assert_eq!(d.update(&at(rects[0], 1, 0)), DialogEvent::None);
    assert_eq!(d.update(&at(rects[0], 0, 1)), DialogEvent::Chose(unsaved::DONT_SAVE));

    let mut d = Dialog::new("New Folder", "")
        .field("Name", "", 64)
        .button(1, "Cancel", libbui::widget::dialog::Kind::Cancel)
        .button(2, "Create", libbui::widget::dialog::Kind::Default)
        .open(Rect::new(0, 0, 800, 600), Theme::active());
    for k in [KeyInput::text("a"), KeyInput::new(Key::Space), KeyInput::text("b")] {
        assert_eq!(d.key(&k), DialogEvent::None);
    }
    assert_eq!(d.text(0), "a b");
    assert_eq!(d.key(&KeyInput::new(Key::Enter)), DialogEvent::Chose(2));
    assert_eq!(d.key(&KeyInput::new(Key::Escape)), DialogEvent::Chose(1));
}

/// A card is as tall as its rows, stands in the middle of it, and ends one
/// padding below its last row, a trailing gap included (ruling DEV-657(5)).
#[test]
fn a_card_is_as_tall_as_its_rows_and_centred() {
    let place = |screen: Rect| {
        let mut c = Column::new(300, 20);
        c.row(40);
        c.gap(10);
        let last = c.row(30);
        c.gap(50);
        let (panel, rows) = c.place(screen);
        (panel, rows[0], rows[last])
    };
    for screen in [Rect::new(0, 0, 1280, 800), Rect::new(7, 9, 1920, 1080)] {
        let (panel, first, last) = place(screen);
        assert_eq!((panel.h, first.y - panel.y, panel.bottom() - last.bottom()), (120, 20, 20));
        assert_eq!((panel.center_x(), panel.center_y()), (screen.center_x(), screen.center_y()));
        assert_eq!((last.x - panel.x, panel.right() - last.right(), last.y - first.bottom()), (20, 20, 10));
    }
    assert_eq!(place(Rect::new(0, 0, 640, 60)).0.y, 0, "a card taller than its screen starts at the top");
}

/// A Command chord that no button answers goes to the focused field (ruling DEV-649 (2)):
/// Command Left moves to the line's start and Command Z undoes typing, neither typing a letter.
#[test]
fn fields_take_command_chords_no_button_answers() {
    let mut d = Dialog::new("New Folder", "")
        .field("Name", "", 64)
        .button(1, "Cancel", libbui::widget::dialog::Kind::Cancel)
        .button(2, "Create", libbui::widget::dialog::Kind::Default)
        .open(Rect::new(0, 0, 800, 600), Theme::active());
    d.key(&KeyInput::text("ab"));
    assert_eq!(d.key(&KeyInput::new(Key::Left).with_modifiers(false, false, false, true)), DialogEvent::None);
    d.key(&KeyInput::text("x"));
    assert_eq!(d.text(0), "xab");
    assert_eq!(d.key(&KeyInput::text("z").with_modifiers(false, false, false, true)), DialogEvent::None);
    assert_eq!(d.text(0), "ab");
}
