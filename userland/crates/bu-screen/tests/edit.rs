use bu_screen::{Decoder, Key, Prompt, Screen};

// bcapture --linux infocmp -1 -x xterm-256color, ncurses-bin 6.5.
// kcbt, kf1..kf63 and the modified cursor and editing keypad entries.
#[test]
fn terminal_keys_are_single_events() {
    let check = |sequence: &str, key: Key| {
        let mut keys = Decoder::default();
        let (last, prefix) = sequence.as_bytes().split_last().unwrap();
        for b in prefix {
            keys.push(&[*b]);
            assert_eq!(keys.take(false), None, "{sequence:?}");
        }
        keys.push(&[*last, b'x']);
        assert_eq!(keys.take(false), Some(key), "{sequence:?}");
        assert_eq!(keys.take(false), Some(Key::Byte(b'x')));
    };
    check("\x1b[Z", Key::Modified(Box::new(Key::Byte(b'\t')), 1));
    // Breenix console contract §5.5. A repeat delivers the same key again.
    for modifier in 9..=16 {
        for suffix in ["", ":2"] {
            for (byte, key) in [(13, Key::Enter), (255, Key::Byte(255))] {
                check(
                    &format!("\x1b[{byte};{modifier}{suffix}u"),
                    Key::Modified(Box::new(key), modifier - 1),
                );
            }
        }
    }
    let letters = [
        Key::Up,
        Key::Down,
        Key::Right,
        Key::Left,
        Key::End,
        Key::Home,
        Key::Function(1),
        Key::Function(2),
        Key::Function(3),
        Key::Function(4),
    ];
    let numbered = [
        (2, Key::Insert),
        (3, Key::Delete),
        (5, Key::PageUp),
        (6, Key::PageDown),
        (15, Key::Function(5)),
        (17, Key::Function(6)),
        (18, Key::Function(7)),
        (19, Key::Function(8)),
        (20, Key::Function(9)),
        (21, Key::Function(10)),
        (23, Key::Function(11)),
        (24, Key::Function(12)),
    ];
    for (end, key) in "ABCDFHPQRS".chars().zip(letters) {
        check(&format!("\x1bO{end}"), key.clone());
        for modifier in 2..=16 {
            for suffix in ["", ":2"] {
                check(
                    &format!("\x1b[1;{modifier}{suffix}{end}"),
                    Key::Modified(Box::new(key.clone()), modifier - 1),
                );
            }
        }
    }
    for (n, key) in numbered {
        check(&format!("\x1b[{n}~"), key.clone());
        for modifier in 2..=16 {
            for suffix in ["", ":2"] {
                check(
                    &format!("\x1b[{n};{modifier}{suffix}~"),
                    Key::Modified(Box::new(key.clone()), modifier - 1),
                );
            }
        }
    }
}

#[test]
fn ambiguous_escape_and_paste() {
    let mut keys = Decoder::default();
    keys.push(b"\x1b");
    assert_eq!(keys.take(false), None);
    assert_eq!(keys.take(true), Some(Key::Escape));
    keys.push(b"\x1b[");
    assert_eq!(keys.take(false), None);
    keys.push(b"D\x1b[200~\xff\x1b[D\x1b[20");
    assert_eq!(keys.take(false), Some(Key::Left));
    assert_eq!(keys.take(true), None);
    keys.push(b"1~");
    assert_eq!(keys.take(false), Some(Key::Paste(b"\xff\x1b[D".to_vec())));
}

/// A paste whose end does not come must not fill the memory, and a caller must
/// not wait for it as for the rest of a key.
#[test]
fn long_paste_comes_in_parts() {
    let mut keys = Decoder::default();
    keys.push(b"\x1b[200~");
    assert_eq!(keys.take(false), None);
    assert!(!keys.is_waiting());
    let text = "\u{4e00}\x1b[200~".repeat(40_000);
    let (mut parts, mut held) = (Vec::new(), 0);
    for bytes in text.as_bytes().chunks(1000) {
        keys.push(bytes);
        held += bytes.len();
        while let Some(key) = keys.take(true) {
            let Key::Paste(part) = key else {
                panic!("{key:?}")
            };
            assert!(std::str::from_utf8(&part).is_ok());
            held -= part.len();
            parts.extend(part);
        }
        assert!(held < 1 << 17, "{held}");
    }
    keys.push(b"\x1b[201~x");
    let Some(Key::Paste(part)) = keys.take(false) else {
        panic!("no end")
    };
    parts.extend(part);
    assert!(parts == text.as_bytes());
    assert_eq!(keys.take(false), Some(Key::Byte(b'x')));
}

#[test]
fn prompt_edits_one_scalar_or_invalid_byte_and_recalls_draft() {
    let mut p = Prompt::default();
    p.edit(Key::Paste("界a".as_bytes().to_vec()));
    p.edit(Key::Left);
    p.edit(Key::Byte(0xff));
    assert_eq!(p.column(), 3);
    p.edit(Key::Left);
    p.edit(Key::Backspace);
    assert_eq!(p.edit(Key::Enter), Some(b"\xffa".to_vec()));
    p.edit(Key::Byte(b'd'));
    p.edit(Key::Up);
    assert_eq!(p.line(), b"\xffa");
    p.edit(Key::Down);
    assert_eq!(p.line(), b"d");
}

#[test]
fn margins_and_paste_are_scoped() {
    let mut out = Vec::new();
    {
        let mut s = Screen::primary(&mut out, false);
        s.scroll_region(2, 5).unwrap();
        s.cursor(4, 3).unwrap();
        s.bracketed_paste(true).unwrap();
    }
    assert_eq!(out, b"\x1b[2;5r\x1b[4;3H\x1b[?2004h\x1b[?2004l\x1b[r");
}
