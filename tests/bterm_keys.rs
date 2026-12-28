//! What Terminal sends a program for a key.
#[path = "../userspace/programs/src/bterm/keys.rs"]
mod keys;
#[path = "../userspace/programs/src/bterm/shortcuts.rs"]
mod shortcuts;

use libbui::{Key, KeyInput};

fn ctrl(text: &str) -> KeyInput<'_> {
    KeyInput::text(text).with_modifiers(false, true, false, false)
}

#[test]
fn terminal_keys_follow_xterm_sequences() {
    let rows: &[(Key, &[u8], &[u8])] = &[
        (Key::Up, b"\x1b[A", b"\x1bOA"), (Key::Down, b"\x1b[B", b"\x1bOB"),
        (Key::Right, b"\x1b[C", b"\x1bOC"), (Key::Left, b"\x1b[D", b"\x1bOD"),
        (Key::Home, b"\x1b[H", b"\x1bOH"), (Key::End, b"\x1b[F", b"\x1bOF"),
        (Key::Delete, b"\x1b[3~", b"\x1b[3~"), (Key::PageUp, b"\x1b[5~", b"\x1b[5~"),
        (Key::PageDown, b"\x1b[6~", b"\x1b[6~"), (Key::F(1), b"\x1bOP", b"\x1bOP"),
        (Key::F(2), b"\x1bOQ", b"\x1bOQ"), (Key::F(3), b"\x1bOR", b"\x1bOR"),
        (Key::F(4), b"\x1bOS", b"\x1bOS"), (Key::Backspace, b"\x7f", b"\x7f"), (Key::Enter, b"\r", b"\r"),
        (Key::Tab, b"\t", b"\t"), (Key::Escape, b"\x1b", b"\x1b"),
    ];
    for &(key, normal, application) in rows {
        assert_eq!(keys::encode(&KeyInput::new(key), false, false), normal, "{key:?}");
        assert_eq!(keys::encode(&KeyInput::new(key), true, false), application, "{key:?} application");
    }
}

#[test]
fn typed_text_goes_as_it_is_and_control_letters_as_control_bytes() {
    // An input method's text, however long, is not a key's.
    for text in ["a", "A", " ", "é界\n", "long input"] {
        assert_eq!(keys::encode(&KeyInput::text(text), false, false), text.as_bytes());
    }
    for letter in b'a'..=b'z' {
        let (letter_text, control) = ((letter as char).to_string(), letter - b'a' + 1);
        // The compositor sends a Control chord's text as its control byte.
        for text in [letter_text.as_str(), (control as char).encode_utf8(&mut [0; 4])] {
            assert_eq!(keys::encode(&ctrl(text), false, false), [control]);
        }
    }
    // The other keys that xterm has a control byte for, and one that it has none for.
    for (text, byte) in [("2", 0), (" ", 0), ("@", 0), ("3", 0x1b), ("[", 0x1b), ("4", 0x1c), ("\\", 0x1c), ("5", 0x1d), ("]", 0x1d),
        ("6", 0x1e), ("^", 0x1e), ("7", 0x1f), ("/", 0x1f), ("_", 0x1f), ("8", 0x7f), ("?", 0x7f), (";", b';')] {
        assert_eq!(keys::encode(&ctrl(text), false, false), [byte], "Control {text}");
    }
}

/// Option puts ESC before what a key sends, and a key that types nothing sends nothing.
#[test]
fn option_and_the_editing_keys() {
    let with = |input: KeyInput<'static>, shift, ctrl, alt| keys::encode(&input.with_modifiers(shift, ctrl, alt, false), false, false);
    assert_eq!(with(KeyInput::text("b"), false, false, true), b"\x1bb");
    assert_eq!(with(KeyInput::text("\u{1}"), false, true, true), b"\x1b\x01");
    assert_eq!(with(KeyInput::text(""), false, false, true), b"");
    assert_eq!(with(KeyInput::new(Key::Enter), false, false, true), b"\x1b\r");
    assert_eq!(with(KeyInput::new(Key::Backspace), false, false, true), b"\x1b\x7f");
    assert_eq!(with(KeyInput::new(Key::Backspace), false, true, false), b"\x08");
}

/// Only Shift alone keeps Page Up and Page Down from the program.
#[test]
fn the_page_keys_that_scroll_the_history() {
    for (key, way, number) in [(Key::PageUp, 1, 5), (Key::PageDown, -1, 6)] {
        let with = |shift, ctrl, alt| KeyInput::new(key).with_modifiers(shift, ctrl, alt, false);
        assert_eq!(shortcuts::pages(&with(true, false, false)), Some(way));
        for (held, input) in [(5, with(false, true, false)), (6, with(true, true, false)), (4, with(true, false, true)), (3, with(false, false, true))] {
            assert!(shortcuts::pages(&input).is_none() && shortcuts::route(&input).is_none(), "{input:?}");
            assert_eq!(keys::encode(&input, false, false), format!("\x1b[{number};{held}~").as_bytes());
        }
    }
}

/// What bwm sends for the number pad, as breengel reads it, against what xterm 398 sent: the keys 7, 5, 0, period,
/// plus, and Enter, without Num Lock and with it, plain and with Control.
#[test]
fn the_number_pad_follows_xterm() {
    use breengel::{Delivered, Event};
    use libbreenix::window::abi::{event_kind, modifier, WindowEvent, EVENT_NUM_LOCK};
    let sent = |keycode, typed: &str, num_lock: bool, ctrl: bool, codes| {
        let mut raw = WindowEvent { keycode, text_len: typed.len() as u32, ..WindowEvent::new(event_kind::KEY_PRESS) };
        raw.text[..typed.len()].copy_from_slice(typed.as_bytes());
        if num_lock { raw.flags = EVENT_NUM_LOCK; }
        if ctrl { raw.modifiers = modifier::CTRL; }
        let event = Delivered::from_raw(&raw);
        assert!(matches!(event.event, Event::KeyPress { .. }));
        let input = event.key_input().unwrap();
        assert_eq!(input.pad.unwrap().num_lock, num_lock);
        String::from_utf8(keys::encode(&input, true, codes)).unwrap()
    };
    for (keycode, with, without, [moves, moves_held, code, code_held]) in [
        (71, "7", "", ["\x1bOH", "\x1b[1;5H", "\x1bOw", "\x1bO5w"]), (76, "5", "", ["\x1bOE", "\x1b[1;5E", "\x1bOu", "\x1bO5u"]),
        (82, "0", "", ["\x1b[2~", "\x1b[2;5~", "\x1bOp", "\x1bO5p"]), (83, ".", "", ["\x1b[3~", "\x1b[3;5~", "\x1bOn", "\x1bO5n"]),
        (78, "+", "+", ["+", "+", "\x1bOk", "\x1bO5k"]), (96, "\r", "\r", ["\r", "\r", "\x1bOM", "\x1bO5M"]),
    ] {
        assert_eq!([sent(keycode, with, true, false, false), sent(keycode, with, true, true, false)], [with, with], "{keycode}");
        assert_eq!([sent(keycode, with, true, false, true), sent(keycode, with, true, true, true)], [code, code_held], "{keycode}");
        assert_eq!([sent(keycode, without, false, false, false), sent(keycode, without, false, true, false)], [moves, moves_held], "{keycode}");
        if !without.is_empty() { assert_eq!(sent(keycode, without, false, false, true), code, "{keycode}"); }
    }
}
