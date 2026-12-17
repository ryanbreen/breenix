use super::*;
use bu_screen::Key;

#[test]
fn insert_margin_and_line_erase_keep_preexisting_text() {
    let mut vi = edit(b"old ", b":set wm=2\rA");
    vi.frame(5, 10, None);
    for b in b"ab cde" {
        vi.key(Key::Byte(*b), &mut io::sink());
    }
    assert_eq!(vi.editor.buffer.bytes(), b"old ab\ncde\n");
    let vi = edit(b"old", b"Aextra\x15new\x1b");
    assert_eq!(vi.editor.buffer.bytes(), b"oldnew\n");
}

#[test]
fn insert_shows_matching_delimiter_then_returns() {
    let mut vi = edit(b"(", b":set sm\rA)");
    assert_eq!(vi.frame(5, 10, None).2, 1);
    assert_eq!(vi.frame(5, 10, None).2, 3);
}

#[test]
fn argument_navigation_and_counted_macro() {
    let vi = edit(b"~\nword", b"\"aylj2@a");
    assert_eq!(vi.editor.buffer.bytes(), b"~\nWOrd\n");
}

#[test]
fn stage3_register_shapes_and_marks_follow_lines() {
    let vi = edit(b"a\xffz\nnext", b"lma\"ayl\"byyGp`a\"ap");
    assert_eq!(vi.editor.buffer.bytes(), b"a\xff\xffz\nnext\na\xffz\n");
}

#[test]
fn stage3_mappings_and_abbreviations() {
    let vi = edit(
        b"here",
        b":map qq A!\r:ab hw hello\rqq hw \x1b:unmap qq\r:una hw\rA hw \x1b",
    );
    assert_eq!(vi.editor.buffer.bytes(), b"here! hello  hw \n");
}

#[test]
fn line_undo_follows_the_line_that_became_current() {
    let deleted = edit(b"a\nb\nc", b"jddU");
    let opened = edit(b"a\nb", b"jOnew\x1bU");
    assert_eq!(deleted.editor.buffer.bytes(), b"a\nc\n");
    assert_eq!(opened.editor.buffer.bytes(), b"a\n\nb\n");
    let edited = edit(b"one", b"rXlrYU");
    assert_eq!(edited.editor.buffer.bytes(), b"one\n");
}

#[test]
fn stage3_shift() {
    let vi = edit(b"one\ntwo\nthree", b":set sw=2\r>>");
    assert_eq!(vi.editor.buffer.bytes(), b"  one\ntwo\nthree\n");
}

#[test]
fn stage3_find_replace_and_repeat() {
    let vi = edit(b"abcabc\nfoo", b"fb;rZ0Rxy\x1bJ");
    assert_eq!(vi.editor.buffer.bytes(), b"xycaZc foo\n");
}

#[test]
fn stage3_filter_preserves_bytes_and_undo() {
    let mut vi = edit(b"\xff\nkeep", b"!!printf 'head\\n'; cat\r");
    assert_eq!(vi.editor.buffer.bytes(), b"head\n\xff\nkeep\n");
    vi.editor.buffer.undo().unwrap();
    assert_eq!(vi.editor.buffer.bytes(), b"\xff\nkeep\n");
}

#[test]
fn stage3_failed_filter_is_atomic() {
    let vi = edit(b"keep", b":%!printf partial; exit 1\r");
    assert_eq!(vi.editor.buffer.bytes(), b"keep\n");
    assert!(!vi.message.is_empty());
}

#[test]
fn ex_shell_repeats_history_inside_arguments() {
    let vi = edit(b"z", b":r !echo one\r:r !echo X ! \\! !\r");
    assert_eq!(vi.editor.buffer.bytes(), b"z\none\nX echo one ! echo one\n");
}

#[test]
fn stage3_filename_never_becomes_shell_syntax() {
    let mut ed = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    let name = b"a'$(printf BAD)\";\xff";
    ed.open(name, &mut io::sink()).unwrap();
    ed.command(br#"r !printf '\%s' "%""#, &mut io::empty(), &mut io::sink())
        .unwrap();
    assert_eq!(ed.buffer.line(1), Some(name.as_slice()));
}

fn edit(text: &[u8], keys: &[u8]) -> Visual {
    let mut ed = Editor::new(Options {
        ex: true,
        ..Default::default()
    });
    ed.buffer
        .edit(
            0,
            0,
            text.split(|&b| b == b'\n').map(std::rc::Rc::from).collect(),
        )
        .unwrap();
    ed.buffer.focus(1);
    ed.buffer.finish();
    let mut vi = Visual::new(ed);
    for &b in keys {
        vi.key(
            match b {
                27 => Key::Escape,
                13 => Key::Enter,
                _ => Key::Byte(b),
            },
            &mut Vec::new(),
        );
    }
    vi
}

#[test]
fn quit_warning_does_not_authorize_discard_on_edit() {
    let vi = edit(b"keep", b"A changes\x1b:q\r:e another\r");
    assert_eq!(vi.editor.buffer.bytes(), b"keep changes\n");
    assert_eq!(vi.message, b"Warning: buffer modified");
}

#[test]
fn failed_vertical_delete_leaves_the_last_line_alone() {
    let vi = edit(b"keep\nlast", b"Gdj");
    assert_eq!(vi.editor.buffer.bytes(), b"keep\nlast\n");
}

#[test]
fn dot_count_replaces_both_operator_and_motion_counts() {
    let vi = edit(b"a b c d e f g h", b"2d2w2.");
    assert_eq!(vi.editor.buffer.bytes(), b"g h\n");
}

#[test]
fn a_visual_put_replaces_the_selection_as_one_change() {
    let vi = edit(b"\xff\xe7\x95\x8c!\nabc", b"vlyj0vlpA!\x1buu\x12\x12");
    assert_eq!(
        vi.editor.buffer.bytes(),
        b"\xff\xe7\x95\x8c!\n\xff\xe7\x95\x8cc!\n"
    );
}
