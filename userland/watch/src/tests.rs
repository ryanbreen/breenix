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

#[test]
fn color_is_opt_out() {
    for (args, expected) in [
        (vec!["cmd"], &b"\x1b[31mx\x1b[39m"[..]),
        (vec!["-C", "cmd"], &b"x"[..]),
    ] {
        let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
        let (opts, _) = options::parse(&args).unwrap().unwrap();
        assert_eq!(
            Display::default().update(b"\x1b[31mx", 1, 4, &opts).0[0],
            expected
        );
    }
}

#[test]
fn charset_reset_is_invisible() {
    assert_eq!(
        Display::default()
            .update(b"a\x1b(B\x1b[m b", 1, 8, &Options::default())
            .0[0],
        b"a b"
    );
}

#[test]
fn padding_is_unchanged() {
    let mut state = Display::default();
    let opts = Options {
        differences: true,
        ..Options::default()
    };
    state.update(b"a", 2, 8, &opts);
    let (rows, changed) = state.update(b"a  \n  ", 2, 8, &opts);
    assert!(!changed && !rows.concat().contains(&27));
}

#[test]
fn recolor_without_marks() {
    let mut state = Display::default();
    let opts = Options {
        color: true,
        differences: true,
        ..Options::default()
    };
    state.update(b"\x1b[31mX\x1b[39m tail\nrow2", 2, 8, &opts);
    let (rows, changed) = state.update(b"\x1b[32mX\x1b[39m tail\nrow2", 2, 8, &opts);
    assert!(!changed);
    assert!(rows[0].starts_with(b"\x1b[32mX"));
    assert_eq!(rows[1], b"row2");
}

#[test]
fn closed_spans_cost_linear_space() {
    let opts = Options {
        color: true,
        ..Options::default()
    };
    let bytes = b"\x1b[31m*\x1b[39m ".repeat(100);
    let (rows, _) = Display::default().update(&bytes, 2, 100, &opts);
    assert!(rows.concat().len() <= bytes.len() * 2);
}
