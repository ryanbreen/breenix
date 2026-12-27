#[path = "../userspace/programs/src/bterm/paste.rs"]
mod paste;
#[path = "../userspace/programs/src/bterm/input.rs"]
mod input;

use std::collections::VecDeque;

#[test]
fn a_paste_keeps_its_text_and_every_line_end_is_one_return() {
    assert_eq!(paste::keys("é🙂\tb\nc\r\nd\re\n\nf".as_bytes(), false), "é🙂\tb\rc\rd\re\r\rf".as_bytes());
}

#[test]
fn a_paste_cannot_end_its_own_marks() {
    let text = b"echo a\x1b[201~\nrm b\x03\x7f\xc2\x9b201~";
    assert_eq!(paste::keys(text, true), b"\x1b[200~echo a[201~\rrm b201~\x1b[201~");
}

/// The kernel copies all that a write offers, so the copying must grow with the paste, not with
/// the paste times the number of writes.
#[test]
fn a_long_paste_to_a_slow_reader_offers_little_more_than_it_sends() {
    const ROOM: usize = 4095;
    let text: Vec<u8> = (0..16 << 20).map(|i: u32| (i % 251) as u8).collect();
    let mut queue = VecDeque::from(text.clone());
    let (mut got, mut offered) = (Vec::with_capacity(text.len()), 0);
    while !queue.is_empty() {
        // The program has read what was there.
        let mut room = ROOM;
        input::flush(&mut queue, |piece| {
            offered += piece.len();
            let n = piece.len().min(room);
            room -= n;
            got.extend_from_slice(&piece[..n]);
            (n != 0).then_some(n)
        });
    }
    assert!(got == text);
    assert!(offered <= 3 * text.len(), "{offered} bytes offered");
}
