use libvt::TermEmu;

#[test]
fn scrollback_keeps_last_1000() {
    let mut vt = TermEmu::new(8, 1);
    for n in 0..1200 {
        vt.feed(format!("{n}\r\n").as_bytes());
    }
    let lines: Vec<String> = vt.scrollback.lines.iter().map(|row|
        row.iter().map(|cell| cell.ch).collect::<String>().trim_end().to_owned()).collect();
    assert_eq!(lines, (200..1200).map(|n| n.to_string()).collect::<Vec<_>>());
    vt.feed(b"\x1b[?1049h");
    for _ in 0..10 { vt.feed(b"alternate\r\n"); }
    vt.feed(b"\x1b[?1049l");
    let after: Vec<String> = vt.scrollback.lines.iter().map(|row|
        row.iter().map(|cell| cell.ch).collect::<String>().trim_end().to_owned()).collect();
    assert_eq!(after, lines);
}

#[test]
fn view_tracks_history_and_returns_to_output() {
    let mut vt = TermEmu::new(4, 2);
    vt.feed(b"one\r\ntwo\r\ntri\r\nfour");
    vt.scroll_view(100);
    assert_eq!(vt.view_offset(), 2);
    assert_eq!((0..3).map(|x| vt.view_cell(x, 0).ch).collect::<String>(), "one");
    vt.scroll_view(-1);
    assert_eq!((0..3).map(|x| vt.view_cell(x, 0).ch).collect::<String>(), "two");
    // The full bottom row has pending wrap: ! scrolls four into the top row.
    vt.feed(b"!");
    assert_eq!(vt.view_offset(), 0);
    assert_eq!((0..3).map(|x| vt.view_cell(x, 0).ch).collect::<String>(), "fou");
    vt.scroll_view(1);
    vt.resize(6, 3);
    assert_eq!((0..6).map(|x| vt.view_cell(x, 0).ch).collect::<String>(), "tri   ");
    vt.scroll_view(isize::MIN);
    assert_eq!(vt.view_offset(), 0);
    vt.feed(b"\x1b[?1049h");
    vt.scroll_view(100);
    assert_eq!(vt.view_offset(), 0);
}

/// Command K (`clear_history`): the cursor's line becomes the top row, the rest of the screen
/// and the history are blank, and a full-screen program's alternate screen is left as it is.
#[test]
fn clear_history_keeps_the_prompt_line() {
    let row = |vt: &TermEmu, y: usize| (0..4).map(|x| vt.cell(x, y).ch).collect::<String>();
    let mut vt = TermEmu::new(4, 3);
    vt.feed(b"one\r\ntwo\r\ntri\r\n$ ");
    assert_eq!(vt.scrollback.lines.len(), 1);
    vt.clear_history();
    assert!(vt.scrollback.lines.is_empty());
    assert_eq!(vt.cursor(), (2, 0));
    assert_eq!(row(&vt, 0), "$   ");
    assert_eq!(row(&vt, 1), "    ");
    assert_eq!(row(&vt, 2), "    ");
    vt.feed(b"\x1b[?1049h\x1b[Hfull");
    vt.clear_history();
    assert_eq!(row(&vt, 0), "full");
}
