#[path = "../userspace/programs/src/bterm/paste.rs"]
mod paste;

#[test]
fn a_paste_keeps_its_text_and_every_line_end_is_one_return() {
    assert_eq!(paste::keys("é🙂\tb\nc\r\nd\re\n\nf".as_bytes(), false), "é🙂\tb\rc\rd\re\r\rf".as_bytes());
}

#[test]
fn a_paste_cannot_end_its_own_marks() {
    let text = b"echo a\x1b[201~\nrm b\x03\x7f\xc2\x9b201~";
    assert_eq!(paste::keys(text, true), b"\x1b[200~echo a[201~\rrm b201~\x1b[201~");
}
