//! POSIX.1-2024 ex, Set, Regular Expressions and Substitute.
use bu_lines::{Editor, Options};

fn editor() -> Editor {
    Editor::new(Options {
        ex: true,
        ..Default::default()
    })
}

#[test]
fn stage3_worker_settings_queries() {
    let mut e = editor();
    let mut out = Vec::new();
    e.command(
        b"se ai ? ai ai? ts ts=4 ts? tags=a\\ b\xff tags",
        &mut std::io::empty(),
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        b"noautoindent\nautoindent\ntabstop=8\ntabstop=4\ntags=a b\xff\n"
    );
    assert!(e
        .command(b"set para=abc", &mut std::io::empty(), &mut out)
        .is_err());
    out.clear();
    e.command(b"set noai", &mut std::io::empty(), &mut out)
        .unwrap();
    e.command(b"set", &mut std::io::empty(), &mut out).unwrap();
    assert!(out.starts_with(b"tabstop=4\ntags=a b\xff\nterm="));
}

#[test]
fn stage3_worker_settings_search() {
    let mut e = editor();
    let mut out = Vec::new();
    e.command(b"a", &mut &b"A.\nAb\n.\n"[..], &mut out).unwrap();
    e.command(b"set nows nomagic ic", &mut std::io::empty(), &mut out)
        .unwrap();
    assert!(e
        .command(b"/a./p", &mut std::io::empty(), &mut out)
        .is_err());
    e.command(b"set ws", &mut std::io::empty(), &mut out)
        .unwrap();
    e.command(b"/a./p", &mut std::io::empty(), &mut out)
        .unwrap();
    e.command(b"set noic", &mut std::io::empty(), &mut out)
        .unwrap();
    assert!(e.command(b"//p", &mut std::io::empty(), &mut out).is_err());
    e.command(b"2s/A\\./&\\&/", &mut std::io::empty(), &mut out)
        .unwrap();
    assert_eq!(e.buffer.bytes(), b"A.\n&Ab\n");
}

#[test]
fn stage3_worker_settings_edcompatible() {
    let mut e = editor();
    let mut out = Vec::new();
    e.command(b"a", &mut &b"aa\naa\naa\naa\n.\n"[..], &mut out)
        .unwrap();
    for cmd in [
        b"set ed".as_slice(),
        b"1s/a/b/g",
        b"2s/a/c/",
        b"3&g",
        b"set noed",
        b"4&",
    ] {
        e.command(cmd, &mut std::io::empty(), &mut out).unwrap();
    }
    assert_eq!(e.buffer.bytes(), b"bb\ncc\nca\nca\n");
}
