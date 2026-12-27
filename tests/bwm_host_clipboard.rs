//! bwm's side of the host's clipboard, with a host that this test plays.
#[path = "../userspace/programs/src/bwm/clipboard.rs"]
mod clipboard;
#[path = "../userspace/programs/src/bwm/clipboard_server.rs"]
#[allow(dead_code)]
mod clipboard_server;
#[path = "../userspace/programs/src/bwm/host_clipboard.rs"]
mod host_clipboard;

use clipboard::{Request, Store, MAX_PAYLOAD};
use clipboard_server::Connection;
use host_clipboard::{Host, WAIT_NS};
use std::cell::RefCell;
use std::io::{self, ErrorKind, Read, Write};
use std::rc::Rc;

const DATA: u32 = 4;
const CAPABILITIES: u32 = 6;
const GRAB: u32 = 7;
const REQUEST: u32 = 8;
const RELEASE: u32 = 9;

/// One end of a stream, which the test keeps a hold of: `input` is read in pieces of
/// at most `piece` bytes.
#[derive(Default)]
struct Pipe { input: Vec<u8>, read: usize, output: Vec<u8>, piece: usize }
#[derive(Clone, Default)]
struct End(Rc<RefCell<Pipe>>);
impl Read for End {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut pipe = self.0.borrow_mut();
        let n = buf.len().min(pipe.input.len() - pipe.read).min(pipe.piece);
        if n == 0 { return Err(ErrorKind::WouldBlock.into()); }
        buf[..n].copy_from_slice(&pipe.input[pipe.read..pipe.read + n]);
        pipe.read += n;
        Ok(n)
    }
}
impl Write for End {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> { self.0.borrow_mut().output.extend_from_slice(buf); Ok(buf.len()) }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

fn words(words: &[u32]) -> Vec<u8> { words.iter().flat_map(|word| word.to_le_bytes()).collect() }

/// A message in chunks of at most `chunk` bytes, as the published protocol has them.
fn message(kind: u32, content: &[u8], chunk: usize) -> Vec<u8> {
    let mut whole = words(&[1, kind, 0, 0, content.len() as u32]);
    whole.extend_from_slice(content);
    whole.chunks(chunk).flat_map(|part| [&words(&[1, part.len() as u32])[..], part].concat()).collect()
}
fn text(bytes: &[u8]) -> Vec<u8> { [&words(&[0, 1])[..], bytes].concat() }

/// A bwm with the programs that use its clipboard, and the host.
struct Desk { host: Host<End>, store: Store, clients: Vec<Connection<End>>, now: u64 }
impl Desk {
    fn new() -> Self {
        let mut desk = Self { host: Host::new(End::default()), store: Store::new(), clients: Vec::new(), now: 5 };
        desk.hears(&message(CAPABILITIES, &words(&[1, 0xffff_ffff]), 1024)).unwrap();
        assert_eq!(desk.says(), [(CAPABILITIES, words(&[0, 1 << 5 | 1 << 6 | 1 << 8 | 1 << 16 | 1 << 17]))]);
        desk
    }
    fn hears(&mut self, bytes: &[u8]) -> io::Result<()> { self.hears_by(bytes, usize::MAX) }
    fn hears_by(&mut self, bytes: &[u8], piece: usize) -> io::Result<()> {
        self.takes_in(bytes, piece)?;
        self.turn();
        Ok(())
    }
    /// The first half of a turn: what the host says is read, and nobody has been answered.
    fn takes_in(&mut self, bytes: &[u8], piece: usize) -> io::Result<()> {
        let port = self.host.stream().clone();
        {
            let mut pipe = port.0.borrow_mut();
            (pipe.input, pipe.read, pipe.piece) = (bytes.to_vec(), 0, piece);
        }
        while port.0.borrow().read < bytes.len() {
            self.host.advance(true, false, &mut self.store)?;
        }
        Ok(())
    }
    fn turn(&mut self) {
        self.host.serve(&mut self.store, &mut self.clients, self.now);
        self.clients.iter_mut().for_each(|c| while c.wants_write() && !c.done() {
            c.advance(false, true, &mut self.store, |_, _| true).unwrap();
        });
    }
    /// What the host has been sent since the last look.
    fn says(&mut self) -> Vec<(u32, Vec<u8>)> {
        while self.host.wants_write() { self.host.advance(false, true, &mut self.store).unwrap(); }
        let sent = std::mem::take(&mut self.host.stream().0.borrow_mut().output);
        let (mut at, mut whole) = (0, Vec::new());
        while at < sent.len() {
            let size = u32::from_le_bytes(sent[at + 4..at + 8].try_into().unwrap()) as usize;
            assert_eq!(sent[at..at + 4], words(&[1]));
            assert!((1..=2048).contains(&size));
            whole.extend_from_slice(&sent[at + 8..at + 8 + size]);
            at += 8 + size;
        }
        let (mut at, mut messages) = (0, Vec::new());
        while at < whole.len() {
            let word = |n: usize| u32::from_le_bytes(whole[at + n * 4..at + n * 4 + 4].try_into().unwrap());
            assert_eq!(word(0), 1);
            let size = word(4) as usize;
            messages.push((word(1), whole[at + 20..at + 20 + size].to_vec()));
            at += 20 + size;
        }
        messages
    }
    fn copy(&mut self, bytes: &[u8]) {
        assert_eq!(self.store.execute(Request { window: 7, op: 1, payload: bytes.to_vec() }).status, 0);
        self.turn();
    }
    /// A program asks for the clipboard. Its number among the clients.
    fn paste(&mut self) -> usize {
        let paste = self.asks();
        self.turn();
        paste
    }
    /// Its question is read, and nothing more of that turn has happened.
    fn asks(&mut self) -> usize {
        let mut request = b"BCLIP001".to_vec();
        request.extend(words(&[2, 0, 7, 0]));
        let mut client = Connection::new(End(Rc::new(RefCell::new(Pipe { input: request, piece: 64, ..Pipe::default() }))), 42);
        client.advance(true, false, &mut self.store, |_, _| true).unwrap();
        self.clients.push(client);
        self.clients.len() - 1
    }
    /// The status and the text that the program got, if it has its answer.
    fn got(&self, client: usize) -> Option<(i32, Vec<u8>)> {
        let reply = &self.clients[client].stream().0.borrow().output;
        (!reply.is_empty()).then(|| (i32::from_le_bytes(reply[..4].try_into().unwrap()), reply[16..].to_vec()))
    }
}

#[test]
fn a_copy_here_is_offered_and_its_text_goes_only_when_asked_for() {
    let mut desk = Desk::new();
    desk.copy("é 🙂\nzwei\n".as_bytes());
    assert_eq!(desk.says(), [(GRAB, words(&[0, 0, 1]))]);
    desk.hears(&message(REQUEST, &words(&[0, 1]), 1024)).unwrap();
    assert_eq!(desk.says(), [(DATA, text("é 🙂\nzwei\n".as_bytes()))]);
    // A type that is not text has no answer but an empty one, and bad UTF-8 is mended.
    desk.hears(&message(REQUEST, &words(&[0, 2]), 1024)).unwrap();
    assert_eq!(desk.says(), [(DATA, words(&[0, 0]))]);
    desk.copy(b"a\xffb");
    desk.hears(&message(REQUEST, &words(&[0, 1]), 1024)).unwrap();
    assert_eq!(desk.says(), [(GRAB, words(&[0, 1, 1])), (DATA, text("a\u{fffd}b".as_bytes()))]);
    desk.copy(b"");
    assert_eq!(desk.says(), [(RELEASE, words(&[0]))]);
}

#[test]
fn the_hosts_text_comes_when_something_pastes_and_is_not_kept() {
    let mut desk = Desk::new();
    desk.copy(b"old");
    desk.says();
    desk.hears(&message(GRAB, &words(&[0, 1, 1]), 1024)).unwrap();
    assert_eq!(desk.says(), [], "nothing is asked for before a paste");
    let long: Vec<u8> = "straße 🙂\n".bytes().cycle().take(14 * 80_000).collect();
    for piece in [usize::MAX, 7, 4096] {
        let (one, two) = (desk.paste(), desk.paste());
        assert_eq!(desk.says(), [(REQUEST, words(&[0, 1]))], "two pastes ask once, and each time anew");
        assert_eq!(desk.host.deadline(), Some(desk.now + WAIT_NS));
        assert_eq!(desk.got(one), None);
        desk.hears_by(&message(DATA, &text(&long), 1024), piece).unwrap();
        assert_eq!(desk.got(one), Some((0, long.to_vec())));
        assert_eq!(desk.got(two), Some((0, long.to_vec())));
        assert_eq!(desk.host.deadline(), None);
    }
    assert_eq!(desk.store.len(), 0);
}

#[test]
fn a_host_that_does_not_answer_holds_no_paste_longer_than_a_second() {
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    let paste = desk.paste();
    desk.now += WAIT_NS - 1;
    desk.turn();
    assert_eq!(desk.got(paste), None);
    desk.now += 1;
    desk.turn();
    assert_eq!(desk.got(paste), Some((-110, vec![])));
    // The late text is nobody's.
    desk.hears(&message(DATA, &text(b"late"), 1024)).unwrap();
    let paste = desk.paste();
    assert_eq!(desk.got(paste), None);
    // Whoever hangs up is not waited for.
    assert!(!desk.clients[paste].retained(true, false));
    desk.clients.clear();
    desk.turn();
    assert_eq!(desk.host.deadline(), None);
}

#[test]
fn a_text_that_nobody_waits_for_any_more_is_not_kept_for_the_next_paste() {
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    // The program goes in the turn that brings the text, and in the second round
    // another one asks in that same turn.
    for another in [false, true] {
        desk.paste();
        assert_eq!(desk.says(), [(REQUEST, words(&[0, 1]))]);
        desk.takes_in(&message(DATA, &text(b"stale"), 1024), usize::MAX).unwrap();
        desk.clients.clear();
        if !another { desk.turn(); }
        let paste = desk.paste();
        assert_eq!(desk.got(paste), None);
        assert_eq!(desk.says(), [(REQUEST, words(&[0, 1]))], "it asks anew");
        desk.hears(&message(DATA, &text(b"fresh"), 1024)).unwrap();
        assert_eq!(desk.got(paste), Some((0, b"fresh".to_vec())));
    }
    // One that asks in the turn that answers another gets a text of its own.
    let one = desk.paste();
    desk.takes_in(&message(DATA, &text(b"one"), 1024), usize::MAX).unwrap();
    let two = desk.paste();
    assert_eq!((desk.got(one), desk.got(two)), (Some((0, b"one".to_vec())), None));
    assert_eq!(desk.says(), [(REQUEST, words(&[0, 1])), (REQUEST, words(&[0, 1]))]);
    desk.hears(&message(DATA, &text(b"two"), 1024)).unwrap();
    assert_eq!(desk.got(two), Some((0, b"two".to_vec())));
}

#[test]
fn a_text_that_comes_after_the_second_is_not_pasted() {
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    let paste = desk.paste();
    // bwm looks again only now, and finds the text there.
    desk.now += WAIT_NS;
    desk.hears(&message(DATA, &text(b"late"), 1024)).unwrap();
    assert_eq!(desk.got(paste), Some((-110, vec![])));
    let paste = desk.paste();
    desk.now += WAIT_NS - 1;
    desk.hears(&message(DATA, &text(b"in time"), 1024)).unwrap();
    assert_eq!(desk.got(paste), Some((0, b"in time".to_vec())));
}

#[test]
fn every_paste_has_a_second_of_its_own() {
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    let start = desk.now;
    let one = desk.paste();
    desk.now += WAIT_NS / 100 * 99;
    let second = desk.now;
    let two = desk.paste();
    assert_eq!(desk.host.deadline(), Some(start + WAIT_NS));
    desk.now = start + WAIT_NS;
    desk.turn();
    assert_eq!((desk.got(one), desk.got(two)), (Some((-110, vec![])), None));
    assert_eq!(desk.host.deadline(), Some(second + WAIT_NS));
    desk.now = second + WAIT_NS - 1;
    desk.hears(&message(DATA, &text(b"text"), 1024)).unwrap();
    assert_eq!(desk.got(two), Some((0, b"text".to_vec())));
    assert_eq!(desk.host.deadline(), None);
    assert_eq!(desk.says(), [(REQUEST, words(&[0, 1]))], "the host is asked once for both");
}

#[test]
fn the_newest_copy_of_either_side_wins() {
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    // A copy here while a paste waits is what it gets.
    let paste = desk.paste();
    desk.copy(b"mine");
    assert_eq!(desk.got(paste), Some((0, b"mine".to_vec())));
    assert_eq!(desk.says(), [(REQUEST, words(&[0, 1])), (GRAB, words(&[0, 1, 1]))]);
    // The host's copy from before that comes late, and one after it counts.
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    assert!(!desk.store.outside());
    desk.hears(&message(GRAB, &words(&[0, 1, 1]), 1024)).unwrap();
    assert!(desk.store.outside());
    // Another copy there while a paste waits: it asks again.
    let paste = desk.paste();
    desk.says();
    desk.hears(&message(GRAB, &words(&[0, 2, 1]), 1024)).unwrap();
    assert_eq!(desk.says(), [(REQUEST, words(&[0, 1]))]);
    desk.hears(&message(DATA, &text(b"new"), 1024)).unwrap();
    assert_eq!(desk.got(paste), Some((0, b"new".to_vec())));
}

#[test]
fn a_picture_or_an_empty_clipboard_pastes_nothing() {
    for news in [message(GRAB, &words(&[0, 5]), 1024), message(GRAB, &words(&[0, 5, 2]), 1024)] {
        let mut desk = Desk::new();
        desk.copy(b"old");
        desk.says();
        desk.hears(&news).unwrap();
        let paste = desk.paste();
        assert_eq!(desk.got(paste), Some((0, vec![])));
        assert_eq!(desk.says(), []);
    }
    let mut desk = Desk::new();
    desk.hears(&message(GRAB, &words(&[0, 0, 1]), 1024)).unwrap();
    desk.hears(&message(RELEASE, &words(&[0]), 1024)).unwrap();
    let paste = desk.paste();
    assert_eq!(desk.got(paste), Some((0, vec![])));
}

#[test]
fn sixteen_mebibytes_pass_and_more_is_refused_without_harm() {
    let mut desk = Desk::new();
    let most = vec![b'x'; MAX_PAYLOAD];
    desk.copy(&most);
    desk.hears(&message(REQUEST, &words(&[0, 1]), 1024)).unwrap();
    let said = desk.says();
    assert_eq!(said[1].0, DATA);
    assert!(said[1].1[8..] == most[..]);
    desk.hears(&message(GRAB, &words(&[0, 1, 1]), 1024)).unwrap();
    for (size, got) in [(MAX_PAYLOAD, MAX_PAYLOAD), (MAX_PAYLOAD + 100, 0)] {
        let paste = desk.paste();
        desk.hears(&message(DATA, &text(&vec![b'y'; size]), 1024)).unwrap();
        assert_eq!(desk.got(paste).map(|(status, text)| (status, text.len())), Some((0, got)));
    }
    let paste = desk.paste();
    desk.hears(&message(DATA, &text(b"next"), 1024)).unwrap();
    assert_eq!(desk.got(paste), Some((0, b"next".to_vec())));
}

#[test]
fn cut_and_false_messages_do_no_harm() {
    let mut desk = Desk::new();
    desk.copy(b"kept");
    desk.says();
    // Too short, of another selection, of a kind that is not known, and a text nobody asked for.
    for kind in [CAPABILITIES, GRAB, REQUEST, RELEASE, DATA, 1, 99] {
        for content in [&[][..], &[0], &[0; 3], &words(&[1, 9, 1])] {
            if kind == CAPABILITIES && content.len() == 12 { continue; }
            desk.hears(&message(kind, content, 3)).unwrap();
        }
    }
    desk.hears(&message(GRAB, &words(&[0]), 1024)).unwrap();
    desk.hears(&message(DATA, &text(b"unasked"), 1024)).unwrap();
    assert_eq!(desk.says(), []);
    assert_eq!(desk.store.read().payload, b"kept");
    // A stream that is not the protocol's ends the use of the port.
    for bytes in [words(&[2, 4, 0]), words(&[1, 2049]), words(&[1, 20, 7, 4, 0, 0, 0])] {
        let error = Desk::new().hears(&bytes).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }
}
