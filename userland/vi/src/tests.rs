use super::*;
use bu_screen::Key;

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
