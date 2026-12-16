use bu_screen::{Decoder, Key, Prompt, Screen};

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
