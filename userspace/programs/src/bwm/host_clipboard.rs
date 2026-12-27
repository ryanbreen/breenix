//! The clipboard of the computer that this machine runs on, joined with bwm's
//! (`docs/gui/shared-clipboard.md`). It speaks the clipboard part of the
//! published SPICE agent protocol over `/dev/host-clipboard`.
//!
//! The host says that it has a new text, and never sends the text itself until a
//! program here pastes. A text copied here is offered to the host the same way.

use super::clipboard::{Reply, Store, MAX_PAYLOAD};
use super::clipboard_server::Connection;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};

/// How long each paste waits for the host's text, all of it included.
pub const WAIT_NS: u64 = 1_000_000_000;

const ETIMEDOUT: i32 = 110;
const PORT: u32 = 1;
const PROTOCOL: u32 = 1;
/// The longest piece of a message that one chunk carries.
const CHUNK: usize = 2048;
const MESSAGE_HEAD: usize = 20;
/// More than a whole text with what the protocol puts before it.
const MESSAGE_MAX: usize = MAX_PAYLOAD + 64;
/// What one call reads or writes, and how many of them one turn of bwm's loop makes.
const PIECE: usize = 64 * 1024;
const PIECES: usize = 16;
/// The most messages that wait for a host that takes none.
const QUEUED: usize = 64;

mod kind {
    pub const CLIPBOARD: u32 = 4;
    pub const ANNOUNCE_CAPABILITIES: u32 = 6;
    pub const GRAB: u32 = 7;
    pub const REQUEST: u32 = 8;
    pub const RELEASE: u32 = 9;
}

// Asked for when needed, one clipboard of several, lines that end with LF, no
// release before a new grab, and numbered grabs.
const CAPABILITIES: u32 = 1 << 5 | 1 << 6 | 1 << 8 | 1 << 16 | 1 << 17;
const TEXT: u32 = 1;
const NONE: u32 = 0;

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn broken(what: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, what)
}

/// Puts the messages together again from the chunks that carry them.
#[derive(Default)]
struct Decoder {
    /// The chunk's head, and what of its content is still to come.
    head: Vec<u8>,
    left: usize,
    message: Vec<u8>,
    /// What is still to come of a message that is longer than any text.
    skipped: usize,
}

impl Decoder {
    /// Take in `bytes`, and give `each` the kind and the content of every message
    /// that they complete. One that is too long comes without its content.
    fn feed(&mut self, mut bytes: &[u8], mut each: impl FnMut(u32, &[u8])) -> io::Result<()> {
        while !bytes.is_empty() {
            if self.left == 0 {
                let (taken, rest) = bytes.split_at(bytes.len().min(8 - self.head.len()));
                bytes = rest;
                self.head.extend_from_slice(taken);
                if self.head.len() == 8 {
                    let (port, size) = (word(&self.head, 0), word(&self.head, 4).unwrap_or(0) as usize);
                    if port != Some(PORT) || size > CHUNK {
                        return Err(broken("a chunk that is not the protocol's"));
                    }
                    self.left = size;
                    self.head.clear();
                }
                continue;
            }
            // A message starts in a chunk of its own, but the content of a
            // chunk may end anywhere in it.
            let need = match word(&self.message, 16) {
                _ if self.skipped != 0 => self.skipped,
                Some(size) => MESSAGE_HEAD + size as usize - self.message.len(),
                None => MESSAGE_HEAD - self.message.len(),
            };
            let (taken, rest) = bytes.split_at(bytes.len().min(self.left).min(need));
            bytes = rest;
            self.left -= taken.len();
            if self.skipped != 0 {
                self.skipped -= taken.len();
                if self.skipped != 0 {
                    continue;
                }
            } else {
                self.message.extend_from_slice(taken);
                let Some(size) = word(&self.message, 16) else { continue };
                if word(&self.message, 0) != Some(PROTOCOL) {
                    return Err(broken("a message of another protocol"));
                }
                if size as usize > MESSAGE_MAX {
                    self.skipped = size as usize;
                    continue;
                }
                if self.message.len() < MESSAGE_HEAD + size as usize {
                    continue;
                }
            }
            let message = std::mem::take(&mut self.message);
            each(word(&message, 4).unwrap_or(0), &message[MESSAGE_HEAD..]);
        }
        Ok(())
    }
}

pub struct Host<S> {
    stream: S,
    decoder: Decoder,
    /// What is still to be sent, and how much of the first of them has been.
    out: VecDeque<Vec<u8>>,
    sent: usize,
    /// Whether the host has said what it can do, before which it takes nothing.
    met: bool,
    /// The number of this side's last grab, and of its next one. Both sides count
    /// their grabs together, so that they agree on which came last.
    mine: u32,
    next: u32,
    /// When the first of the pastes that wait for the host gives up. None waits without it.
    until: Option<u64>,
    /// The host's text, from when it came until the next `serve`.
    answer: Option<Vec<u8>>,
}

impl<S: Read + Write> Host<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream, decoder: Decoder::default(), out: VecDeque::new(), sent: 0, met: false, mine: 0, next: 0,
            until: None, answer: None,
        }
    }

    pub fn stream(&self) -> &S { &self.stream }
    pub fn wants_write(&self) -> bool { !self.out.is_empty() }
    pub fn deadline(&self) -> Option<u64> { self.until }

    /// Move what can be moved without a wait. After an error the port is of no more use.
    pub fn advance(&mut self, readable: bool, writable: bool, store: &mut Store) -> io::Result<()> {
        if readable {
            let mut piece = vec![0; PIECE];
            for _ in 0..PIECES {
                match self.stream.read(&mut piece) {
                    Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                    Ok(n) => {
                        let mut decoder = std::mem::take(&mut self.decoder);
                        let fed = decoder.feed(&piece[..n], |kind, content| self.hear(kind, content, store));
                        self.decoder = decoder;
                        fed?;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => (),
                    Err(e) => return Err(e),
                }
            }
        }
        if writable {
            for _ in 0..PIECES {
                let Some(first) = self.out.front() else { break };
                match self.stream.write(&first[self.sent..first.len().min(self.sent + PIECE)]) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(n) => {
                        self.sent += n;
                        if self.sent == first.len() {
                            self.sent = 0;
                            self.out.pop_front();
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => (),
                    Err(e) => return Err(e),
                }
            }
        }
        if self.out.len() > QUEUED {
            return Err(broken("the host takes nothing"));
        }
        Ok(())
    }

    /// Tell the host of what was copied here, and answer the pastes that wait for
    /// the host's text, which this asks for.
    pub fn serve<C: Read + Write>(&mut self, store: &mut Store, clients: &mut [Connection<C>], now: u64) {
        if store.take_copied() && self.met {
            self.offer(store);
        }
        // It is for the pastes that already waited when it came, and is not kept for a later one.
        let answer = self.answer.take().map(|payload| Reply { status: 0, serial: store.serial(), payload });
        let mut asked = self.until.take().is_some() && answer.is_none();
        for client in clients.iter_mut().filter(|client| client.waiting()) {
            if client.until.is_some_and(|until| until <= now) {
                // Also when the text is here now: a program that gave up on it must not get it.
                client.answer(&Reply::error(-ETIMEDOUT, store.serial()));
            } else if !store.outside() {
                // Another copy was made here meanwhile.
                client.answer(&store.read());
            } else if let (Some(_), Some(answer)) = (client.until, &answer) {
                client.answer(answer);
            } else {
                let until = *client.until.get_or_insert(now.saturating_add(WAIT_NS));
                self.until = Some(self.until.map_or(until, |first| first.min(until)));
                if !std::mem::replace(&mut asked, true) {
                    self.say(kind::REQUEST, &TEXT.to_le_bytes());
                }
            }
        }
    }

    fn offer(&mut self, store: &Store) {
        if store.len() == 0 {
            self.say(kind::RELEASE, &[]);
            return;
        }
        self.mine = self.next;
        self.next = self.next.wrapping_add(1);
        self.say(kind::GRAB, &[self.mine.to_le_bytes(), TEXT.to_le_bytes()].concat());
    }

    /// Send a message about the clipboard, which is the first of the protocol's three.
    fn say(&mut self, kind: u32, content: &[u8]) {
        self.send(kind, &[&[0; 4], content]);
    }

    fn send(&mut self, kind: u32, parts: &[&[u8]]) {
        let size: usize = parts.iter().map(|part| part.len()).sum();
        let mut message = Vec::with_capacity(MESSAGE_HEAD + size);
        message.extend_from_slice(&PROTOCOL.to_le_bytes());
        message.extend_from_slice(&kind.to_le_bytes());
        message.extend_from_slice(&[0; 8]);
        message.extend_from_slice(&(size as u32).to_le_bytes());
        for part in parts {
            message.extend_from_slice(part);
        }
        let mut chunks = Vec::with_capacity(message.len() + message.len().div_ceil(CHUNK) * 8);
        for chunk in message.chunks(CHUNK) {
            chunks.extend_from_slice(&PORT.to_le_bytes());
            chunks.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            chunks.extend_from_slice(chunk);
        }
        self.out.push_back(chunks);
    }

    /// One message of the host. One that is cut short or of an unknown kind says nothing.
    fn hear(&mut self, kind: u32, content: &[u8], store: &mut Store) {
        if kind == kind::ANNOUNCE_CAPABILITIES {
            if word(content, 0) == Some(1) {
                self.send(kind, &[&0u32.to_le_bytes(), &CAPABILITIES.to_le_bytes()]);
            }
            if !std::mem::replace(&mut self.met, true) && store.len() != 0 {
                self.offer(store);
            }
            return;
        }
        // The other selections are of no use here. A text that is too long comes with nothing.
        let content = match content.split_first_chunk::<4>() {
            Some(([0, ..], content)) => content,
            None if kind == kind::CLIPBOARD => &[],
            _ => return,
        };
        match kind {
            kind::GRAB => {
                let Some(number) = word(content, 0).filter(|&number| number >= self.mine) else { return };
                self.next = number.wrapping_add(1);
                let text = content[4..].chunks_exact(4).any(|kind| word(kind, 0) == Some(TEXT));
                store.give_way(text);
                // The host forgets what it was asked for when it has something new.
                self.answer = None;
                if self.until.is_some() && text {
                    self.say(kind::REQUEST, &TEXT.to_le_bytes());
                }
            }
            kind::RELEASE if store.outside() => store.give_way(false),
            kind::REQUEST => {
                let text = store.read().payload;
                let text = match String::from_utf8_lossy(&text) {
                    Cow::Borrowed(_) => text,
                    Cow::Owned(text) => text.into_bytes(),
                };
                let (kind, text) = match word(content, 0) {
                    Some(TEXT) if text.len() <= MAX_PAYLOAD => (TEXT, &text[..]),
                    Some(TEXT) => (TEXT, &[][..]),
                    _ => (NONE, &[][..]),
                };
                self.send(kind::CLIPBOARD, &[&[0; 4], &kind.to_le_bytes(), text]);
            }
            kind::CLIPBOARD if self.until.is_some() => {
                self.answer = Some(content.get(4..).unwrap_or_default().to_vec());
            }
            _ => {}
        }
    }
}
