//! Terminal says `TERM=xterm-256color`. This goes through that entry of terminfo as ncurses 6.5's
//! `infocmp -x` prints it: what each capability writes has its effect in libvt, and what each key
//! capability names is what the key sends.
#[path = "../userspace/programs/src/bterm/keys.rs"]
mod keys;
#[path = "../userspace/programs/src/bterm/newer.rs"]
mod newer;

use libbui::{Key, KeyInput};
use libvt::{Color, TermEmu, BG_COLOR, FG_COLOR};
#[allow(unused_imports)]
use newer::{Cell as _, Emulator as _};

/// Five rows of ten letters, with the cursor in the middle one, and then `input`.
fn after(input: &str) -> TermEmu {
    let mut vt = TermEmu::new_wide(10, 5);
    vt.feed(b"abcdefghij\r\nbbbbbbbbbb\r\ncdefghijkl\r\ndddddddddd\r\neeeeeeeeee\x1b[3;4H");
    vt.feed(input.as_bytes());
    vt
}

fn rows(vt: &TermEmu) -> String {
    let rows: Vec<String> = (0..5).map(|y| (0..10).map(|x| vt.cell(x, y).ch).collect::<String>().trim_end().to_owned()).collect();
    rows.join("/")
}

const ALL: &str = "abcdefghij/bbbbbbbbbb/cdefghijkl/dddddddddd/eeeeeeeeee";

#[test]
fn what_moves_the_cursor() {
    for (name, sequence, cursor) in [
        ("cup", "\x1b[2;5H", (4, 1)), ("home", "\x1b[H", (0, 0)), ("cr", "\r", (0, 2)), ("hpa", "\x1b[7G", (6, 2)), ("vpa", "\x1b[5d", (3, 4)),
        ("cub1", "\x08", (2, 2)), ("cub", "\x1b[2D", (1, 2)), ("cuf1", "\x1b[C", (4, 2)), ("cuf", "\x1b[3C", (6, 2)),
        ("cuu1", "\x1b[A", (3, 1)), ("cuu", "\x1b[2A", (3, 0)), ("cud1", "\n", (3, 3)), ("cud", "\x1b[2B", (3, 4)), ("nel", "\x1bE", (0, 3)),
        ("ht", "\t", (8, 2)), ("cbt", "\x1b[Z", (0, 2)), ("hts", "\x1b[6G\x1bH\r\t", (5, 2)), ("tbc", "\x1b[3g\t", (9, 2)),
        ("sc and rc", "\x1b7\x1b[H\x1b8", (3, 2)), ("bel", "\x07", (3, 2)), ("smm and rmm", "\x1b[?1034h\x1b[?1034l", (3, 2)),
        // There is no printer.
        ("mc0, mc4, and mc5", "\x1b[i\x1b[5i\x1b[4i", (3, 2)),
    ] {
        let vt = after(sequence);
        assert_eq!((rows(&vt).as_str(), vt.cursor()), (ALL, cursor), "{name}");
    }
}

#[test]
fn what_changes_the_screen() {
    for (name, sequence, expected) in [
        ("clear", "\x1b[H\x1b[2J", "////"),
        ("ed", "\x1b[J", "abcdefghij/bbbbbbbbbb/cde//"),
        ("el", "\x1b[K", "abcdefghij/bbbbbbbbbb/cde/dddddddddd/eeeeeeeeee"),
        ("el1", "\x1b[1K", "abcdefghij/bbbbbbbbbb/    ghijkl/dddddddddd/eeeeeeeeee"),
        ("ech", "\x1b[2X", "abcdefghij/bbbbbbbbbb/cde  hijkl/dddddddddd/eeeeeeeeee"),
        ("dch1", "\x1b[P", "abcdefghij/bbbbbbbbbb/cdeghijkl/dddddddddd/eeeeeeeeee"),
        ("dch", "\x1b[3P", "abcdefghij/bbbbbbbbbb/cdeijkl/dddddddddd/eeeeeeeeee"),
        ("ich", "\x1b[2@", "abcdefghij/bbbbbbbbbb/cde  fghij/dddddddddd/eeeeeeeeee"),
        ("smir and rmir", "\x1b[4hX\x1b[4lY", "abcdefghij/bbbbbbbbbb/cdeXYghijk/dddddddddd/eeeeeeeeee"),
        ("dl1", "\x1b[M", "abcdefghij/bbbbbbbbbb/dddddddddd/eeeeeeeeee/"),
        ("dl", "\x1b[2M", "abcdefghij/bbbbbbbbbb/eeeeeeeeee//"),
        ("il1", "\x1b[L", "abcdefghij/bbbbbbbbbb//cdefghijkl/dddddddddd"),
        ("il", "\x1b[2L", "abcdefghij/bbbbbbbbbb///cdefghijkl"),
        ("ind", "\x1b[5H\n", "bbbbbbbbbb/cdefghijkl/dddddddddd/eeeeeeeeee/"),
        ("indn", "\x1b[2S", "cdefghijkl/dddddddddd/eeeeeeeeee//"),
        ("ri", "\x1b[H\x1bM", "/abcdefghij/bbbbbbbbbb/cdefghijkl/dddddddddd"),
        ("rin", "\x1b[2T", "//abcdefghij/bbbbbbbbbb/cdefghijkl"),
        ("csr", "\x1b[2;4r\x1b[4d\n", "abcdefghij/cdefghijkl/dddddddddd//eeeeeeeeee"),
        ("rep", "X\x1b[3b", "abcdefghij/bbbbbbbbbb/cdeXXXXjkl/dddddddddd/eeeeeeeeee"),
        ("rmam", "\x1b[?7l12345678", "abcdefghij/bbbbbbbbbb/cde1234568/dddddddddd/eeeeeeeeee"),
        ("smam", "\x1b[?7l\x1b[?7h12345678", "abcdefghij/bbbbbbbbbb/cde1234567/8ddddddddd/eeeeeeeeee"),
        ("xenl", "\x1b[8G123\r4", "abcdefghij/bbbbbbbbbb/4defghi123/dddddddddd/eeeeeeeeee"),
        ("smacs, acsc, and rmacs", "\x1b(0lqk\x1b(Bq", "abcdefghij/bbbbbbbbbb/cde┌─┐qjkl/dddddddddd/eeeeeeeeee"),
        ("smcup", "\x1b[?1049h\x1b[22;0;0t", "////"),
        ("rmcup", "\x1b[?1049h\x1b[22;0;0tX\x1b[?1049l\x1b[23;0;0t", ALL),
        ("meml and memu", "\x1bl\x1b[5H\n\x1bm", "abcdefghij/bbbbbbbbbb/dddddddddd/eeeeeeeeee/"),
        ("smglp", "\x1b[?69h\x1b[3s\x1b[3;9Hxyz", "abcdefghij/bbbbbbbbbb/cdefghijxy/ddzddddddd/eeeeeeeeee"),
        ("smgrp", "\x1b[?69h\x1b[;8s\x1b[3;7Hxyz", "abcdefghij/bbbbbbbbbb/cdefghxykl/zddddddddd/eeeeeeeeee"),
        ("smglr", "\x1b[?69h\x1b[3;8s\x1b[3;7Hxyz", "abcdefghij/bbbbbbbbbb/cdefghxykl/ddzddddddd/eeeeeeeeee"),
        ("mgc", "\x1b[?69h\x1b[3;8s\x1b[?69l\x1b[3;7Hxyz", "abcdefghij/bbbbbbbbbb/cdefghxyzl/dddddddddd/eeeeeeeeee"),
        ("is2 and rs2", "\x1b[2;4r\x1b[4h\x1b[!p\x1b[?3;4l\x1b[4l\x1b>\x1b[5H\n", "bbbbbbbbbb/cdefghijkl/dddddddddd/eeeeeeeeee/"),
        ("rs1", "\x1bc\x1b]104\x07", "////"),
    ] {
        assert_eq!(rows(&after(sequence)), expected, "{name}");
    }
    // E3: the history goes, and the screen stays.
    let mut vt = after("\x1b[5H\n\n");
    assert_eq!(vt.scrollback.lines.len(), 2);
    vt.feed(b"\x1b[3J");
    assert_eq!((vt.scrollback.lines.len(), rows(&vt).as_str()), (0, "cdefghijkl/dddddddddd/eeeeeeeeee//"));
}

/// What text looks like: its colors, and then bold, underlined, inverse, italic, struck, blinking.
fn look(sequence: &str) -> (Color, Color, [bool; 6]) {
    let vt = after(&format!("{sequence}X"));
    let cell = vt.cell(3, 2);
    assert_eq!(cell.ch, 'X', "{sequence:?} left text");
    (cell.fg, cell.bg, [cell.bold, cell.underline, cell.inverse, cell.italic(), cell.struck(), cell.blinks()])
}

#[test]
fn what_text_looks_like() {
    let plain = [false; 6];
    let with = |n: usize| std::array::from_fn(|i| i == n);
    let (red, _, _) = look("\x1b[31m");
    let (faint, _, _) = look("\x1b[2m");
    assert!(red != FG_COLOR && faint != FG_COLOR);
    let bright = look("\x1b[91m").0;
    for (name, sequence, expected) in [
        ("bold", "\x1b[1m", (FG_COLOR, BG_COLOR, with(0))), ("smul", "\x1b[4m", (FG_COLOR, BG_COLOR, with(1))),
        ("rev", "\x1b[7m", (FG_COLOR, BG_COLOR, with(2))), ("smso", "\x1b[7m", (FG_COLOR, BG_COLOR, with(2))),
        ("sitm", "\x1b[3m", (FG_COLOR, BG_COLOR, with(3))), ("smxx", "\x1b[9m", (FG_COLOR, BG_COLOR, with(4))),
        ("blink", "\x1b[5m", (FG_COLOR, BG_COLOR, with(5))), ("invis", "\x1b[8m", (BG_COLOR, BG_COLOR, plain)),
        ("rmul", "\x1b[4m\x1b[24m", (FG_COLOR, BG_COLOR, plain)), ("rmso", "\x1b[7m\x1b[27m", (FG_COLOR, BG_COLOR, plain)),
        ("ritm", "\x1b[3m\x1b[23m", (FG_COLOR, BG_COLOR, plain)), ("rmxx", "\x1b[9m\x1b[29m", (FG_COLOR, BG_COLOR, plain)),
        ("sgr0", "\x1b[1;2;3;4;5;7;8;9;31;42m\x1b(B\x1b[m", (FG_COLOR, BG_COLOR, plain)),
        ("sgr", "\x1b(B\x1b[0;1;4;7;5m", (FG_COLOR, BG_COLOR, [true, true, true, false, false, true])),
        ("setaf 1", "\x1b[31m", (red, BG_COLOR, plain)), ("setaf 9", "\x1b[91m", (bright, BG_COLOR, plain)),
        ("setaf 196", "\x1b[38;5;196m", (Color::rgb(255, 0, 0), BG_COLOR, plain)),
        ("setab 1", "\x1b[41m", (FG_COLOR, red, plain)), ("setab 9", "\x1b[101m", (FG_COLOR, bright, plain)),
        ("setab 196", "\x1b[48;5;196m", (FG_COLOR, Color::rgb(255, 0, 0), plain)),
        ("op", "\x1b[31;42m\x1b[39;49m", (FG_COLOR, BG_COLOR, plain)),
        ("initc", "\x1b]4;1;rgb:12/34/56\x1b\\\x1b[31m", (Color::rgb(0x12, 0x34, 0x56), BG_COLOR, plain)),
        ("oc", "\x1b]4;1;rgb:12/34/56\x1b\\\x1b]104\x07\x1b[31m", (red, BG_COLOR, plain)),
    ] {
        assert_eq!(look(sequence), expected, "{name}");
    }
    // bce: what is erased has the background of the pen.
    assert_eq!(after("\x1b[41m\x1b[K").cell(5, 2).bg, red);
}

#[test]
fn modes_and_questions() {
    let cursor = |vt: &TermEmu| (vt.cursor_visible(), vt.cursor_shape(), vt.cursor_blinks(), vt.cursor_color());
    for (name, sequence, expected) in [
        ("civis", "\x1b[?25l", (false, 0, false, None)), ("cnorm", "\x1b[?25l\x1b[?12h\x1b[?12l\x1b[?25h", (true, 0, false, None)),
        ("cvvis", "\x1b[?12;25h", (true, 0, true, None)), ("Ss", "\x1b[5 q", (true, 3, true, None)), ("Se", "\x1b[2 q", (true, 1, false, None)),
        ("Cs", "\x1b]12;#123456\x07", (true, 0, false, Some(Color::rgb(0x12, 0x34, 0x56)))),
        ("Cr", "\x1b]12;#123456\x07\x1b]112\x07", (true, 0, false, None)),
    ] {
        let vt = after(sequence);
        assert_eq!((cursor(&vt), rows(&vt).as_str()), (expected, ALL), "{name}");
    }
    assert!(after("\x1b[?5h").reversed() && !after("\x1b[?5h\x1b[?5l").reversed(), "flash");
    assert!(after("\x1b[?1h\x1b=").application_cursor_keys() && !after("\x1b[?1h\x1b=\x1b[?1l\x1b>").application_cursor_keys(), "smkx and rmkx");
    assert!(after("\x1b[?2004h").bracketed_paste() && !after("\x1b[?2004h\x1b[?2004l").bracketed_paste(), "BE and BD");
    let sent = |sequence: &str, act: fn(&mut TermEmu)| {
        let mut vt = after(sequence);
        act(&mut vt);
        String::from_utf8(vt.replies.drain(..).collect()).unwrap()
    };
    for (name, sequence, act, expected) in [
        ("XM, kmous, and xm", "\x1b[?1006;1000h", (|vt| { vt.mouse(0, false, 4, 1); vt.mouse(0, true, 4, 1) }) as fn(&mut TermEmu), "\x1b[<0;5;2M\x1b[<0;5;2m"),
        ("XM 0", "\x1b[?1006;1000h\x1b[?1006;1000l", |vt| vt.mouse(0, false, 4, 1), ""),
        ("fe, kxIN, and kxOUT", "\x1b[?1004h", |vt| { vt.focus(true); vt.focus(false) }, "\x1b[I\x1b[O"),
        ("fd", "\x1b[?1004h\x1b[?1004l", |vt| vt.focus(true), ""),
        ("u7 and u6", "\x1b[6n", |_| {}, "\x1b[3;4R"),
        ("u9 and u8", "\x1b[c", |_| {}, "\x1b[?1;2c"),
        ("RV and rv", "\x1b[>c", |_| {}, "\x1b[>41;300;0c"),
        ("XR and xr", "\x1b[>0q", |_| {}, "\x1bP>|libvt\x1b\\"),
    ] {
        assert_eq!(sent(sequence, act), expected, "{name}");
    }
}

#[test]
fn what_the_keys_send() {
    let send = |key, shift, ctrl, alt, application| {
        String::from_utf8(keys::encode(&KeyInput::new(key).with_modifiers(shift, ctrl, alt, false), application, false)).unwrap()
    };
    // kent and kb2, which are the number pad's Enter and 5 without Num Lock.
    let pad = |key, types, codes| {
        let input = KeyInput { pad: Some(libbui::Pad { types, num_lock: false }), ..KeyInput::new(key) };
        String::from_utf8(keys::encode(&input, true, codes)).unwrap()
    };
    let codes = after("\x1b[?1h\x1b=").keypad_codes(false);
    assert_eq!([pad(Key::Enter, '\r', codes), pad(Key::Char, '5', codes)], ["\x1bOM", "\x1bOE"]);
    // The programs that read this entry turn application mode on with smkx.
    for (name, key, expected) in [
        ("kcuu1", Key::Up, "\x1bOA"), ("kcud1", Key::Down, "\x1bOB"), ("kcuf1", Key::Right, "\x1bOC"), ("kcub1", Key::Left, "\x1bOD"),
        ("khome", Key::Home, "\x1bOH"), ("kend", Key::End, "\x1bOF"), ("kich1", Key::Insert, "\x1b[2~"), ("kdch1", Key::Delete, "\x1b[3~"),
        ("kpp", Key::PageUp, "\x1b[5~"), ("knp", Key::PageDown, "\x1b[6~"), ("kbs", Key::Backspace, "\x7f"),
    ] {
        assert_eq!(send(key, false, false, false, true), expected, "{name}");
    }
    assert_eq!(send(Key::Tab, true, false, false, true), "\x1b[Z", "kcbt");
    // kUP, kUP3 to kUP7, and so on: 2 is Shift, 3 Alt, 4 Alt and Shift, 5 Control, and 6 with Shift, and 7 with Alt.
    let held = [(2, true, false, false), (3, false, false, true), (4, true, false, true), (5, false, true, false), (6, true, true, false), (7, false, true, true)];
    for (key, start, end) in [
        (Key::Up, "1", 'A'), (Key::Down, "1", 'B'), (Key::Right, "1", 'C'), (Key::Left, "1", 'D'), (Key::Home, "1", 'H'), (Key::End, "1", 'F'),
        (Key::Insert, "2", '~'), (Key::Delete, "3", '~'), (Key::PageUp, "5", '~'), (Key::PageDown, "6", '~'),
    ] {
        for (number, shift, ctrl, alt) in held {
            for application in [false, true] {
                assert_eq!(send(key, shift, ctrl, alt, application), format!("\x1b[{start};{number}{end}"), "{key:?}");
            }
        }
    }
    // kf1 to kf63: twelve with nothing held, with Shift, Control, Control and Shift, Alt, and three with Alt and Shift.
    let last = ["P", "Q", "R", "S", "15~", "17~", "18~", "19~", "20~", "21~", "23~", "24~"];
    for (row, (shift, ctrl, alt)) in [(false, false, false), (true, false, false), (false, true, false), (true, true, false), (false, false, true), (true, false, true)]
        .into_iter().enumerate() {
        let number = ["", "2", "5", "6", "3", "4"][row];
        for (n, last) in last.iter().enumerate() {
            let expected = match (last.strip_suffix('~'), number) {
                (None, "") => format!("\x1bO{last}"),
                (None, _) => format!("\x1b[1;{number}{last}"),
                (Some(code), "") => format!("\x1b[{code}~"),
                (Some(code), _) => format!("\x1b[{code};{number}~"),
            };
            assert_eq!(send(Key::F(n as u8 + 1), shift, ctrl, alt, true), expected, "kf{}", row * 12 + n + 1);
        }
    }
}
