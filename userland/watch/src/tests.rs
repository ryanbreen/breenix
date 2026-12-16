use super::*;

#[test]
fn reverse_ends_before_next_row() {
    let mut state = Display::default();
    let opts = Options {
        differences: true,
        ..Options::default()
    };
    state.update(b"one\nab", 2, 8, &opts);
    let (lines, _) = state.update(b"two\nac", 2, 8, &opts);
    let mut out = Vec::new();
    Screen::new(&mut out, true)
        .unwrap()
        .draw(2, 8, &lines, false)
        .unwrap();
    let boundary = b"two\x1b(B\x1b[m\x1b[2;1Ha";
    assert!(out.windows(boundary.len()).any(|w| w == boundary));
}
#[test]
fn clipped_bytes_and_permanent_changes() {
    let mut state = Display::default();
    let opts = Options {
        no_wrap: true,
        differences: true,
        permanent: true,
        ..Options::default()
    };
    let mut draw = |data: &[u8]| state.update(data, 2, 2, &opts);
    assert_eq!(draw(b"\xffa!\nb").0, [b"\xffa".to_vec(), b"b".to_vec()]);
    assert!(!draw(b"\xffa?\nb").1);
    let (changed, yes) = draw(b"\xfea?\nb");
    assert!(yes);
    assert_eq!(changed[0], b"\x1b(B\x1b[0;7m\xfe\x1b(B\x1b[ma");
    assert_eq!(draw(b"\xfea?\nb").0, changed);
}

#[test]
fn wide_wrap_and_escape_filter() {
    let mut state = Display::default();
    let (lines, _) = state.update("a界\u{1b}[2Jz".as_bytes(), 2, 3, &Options::default());
    assert_eq!(lines, ["a界".as_bytes().to_vec(), b"z".to_vec()]);
}
