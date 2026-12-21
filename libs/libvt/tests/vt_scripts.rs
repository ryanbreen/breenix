#[path = "../../../userspace/programs/src/vt_script_test/scripts.rs"]
mod scripts;
use libvt::{Color, TermEmu};

#[test]
fn scripts_produce_the_guest_screen_literals() {
    for (name, lines, red, cursor) in [
        ("vt-screen", ["Hello red!", "moved", "", "", ""], Some((6, 9)), (5, 1)),
        ("scroll-region", ["top", "inserted", "two", "", "bottom"], None, (0, 0)),
        ("alt-screen", ["main restored", "", "", "", ""], None, (13, 0)),
        // bterm's TermEmu is wide-cell: 界 takes two columns, so B ends at column 5.
        ("utf8", ["Aé界�B", "", "", "", ""], None, (6, 0)),
    ] {
        let mut vt = TermEmu::new_wide(40, 10);
        for byte in scripts::script(name).expect("named script") { vt.feed(&[*byte]); }
        for (y, expected) in lines.iter().enumerate() {
            let line: String = (0..40).filter_map(|x| vt.view_text_char(x, y)).collect();
            assert_eq!(line.trim_end(), *expected, "{name} row {y}");
            for x in 0..40 {
                let cell = vt.cell(x, y);
                let expected_fg = if y == 0 && red.is_some_and(|(start, end)| (start..end).contains(&x)) { Color::rgb(224,91,91) } else { Color::rgb(204,204,204) };
                assert_eq!(cell.fg, expected_fg, "{name} at {x},{y}");
                assert_eq!((cell.bg, cell.bold, cell.underline, cell.inverse), (Color::rgb(30,30,40), false, false, false));
            }
        }
        assert_eq!(vt.cursor(), cursor, "{name}");
        assert!(!vt.alternate_screen(), "{name}");
        for y in 5..10 { assert!((0..40).all(|x| vt.cell(x, y).ch == ' '), "{name} row {y}"); }
    }
}

#[test]
fn scripted_screen_waits_for_input_after_output() {
    struct Input;
    impl std::io::Read for Input {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            assert!(!bytes.is_empty(), "an empty read cannot hold the scripted screen");
            Ok(0)
        }
    }
    let bytes = scripts::script("utf8").unwrap();
    let mut output = Vec::new();
    scripts::write_and_hold(&mut Input, &mut output, bytes).unwrap();
    assert_eq!(output, bytes);
}

#[test]
fn scroll_region_script_rejects_noop_operations() {
    let script = scripts::script("scroll-region").unwrap();
    let operations: [&[u8]; 6] = [b"\x1b[2;4r", b"\x1bD", b"\x1bM", b"\x1b[1L", b"\x1b[1M", b"\x1b[r"];
    let screen = |bytes: &[u8]| {
        let mut vt = TermEmu::new(40, 10);
        vt.feed(bytes);
        ((0..10).flat_map(|y| (0..40).map(move |x| (x, y)))
            .map(|(x, y)| vt.cell(x, y).ch).collect::<String>(), vt.cursor())
    };
    let expected = screen(script);
    for disabled in operations.iter().map(|op| vec![*op]).chain(std::iter::once(operations.to_vec())) {
        let mut mutated = script.to_vec();
        for op in &disabled {
            let at = mutated.windows(op.len()).position(|part| part == *op).unwrap();
            mutated.drain(at..at + op.len());
        }
        assert_ne!(screen(&mutated), expected, "no-op operations: {disabled:?}");
    }
}
