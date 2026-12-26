//! One connection between two computers, for all the drawings that they share.
//!
//! Each side tells the other what is open there, and which drawing its user looks at. Whoever opens a drawing of the
//! other's makes a visit of it: a session of its own (`crate::host`, `crate::peer`), whose frames go between those of
//! the others, behind an `On` that says whose they are. A drawing that nobody visits sends nothing.
use crate::{queue::{SendError, Transport}, wire::{self, DecodeError, Looks, Message, Open}};
use alloc::vec::Vec;
use core::convert::Infallible;

/// A visit, as one of the two sides sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Visit {
    /// The drawing is this side's, and the other one is the visitor.
    pub mine: bool,
    /// The visitor's number for it, which it uses once on a line.
    pub visit: u32,
    /// The owner's number for the drawing.
    pub drawing: u32,
}

/// What came on a line.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    Ask { version: u16, key: u64, name: Vec<u8> },
    Answer { version: u16, key: u64, looks: Looks, drawings: Vec<Open> },
    /// A frame of a visit's session, as it came.
    Frame(Visit, Vec<u8>),
}

/// So much waits for the network at most, and the rest in the queue of each session, where a newer presence replaces an
/// older one.
pub const ROOM: usize = 128 << 10;
/// What one session puts on the line before the next has its turn.
pub const TURN: usize = 64 << 10;

#[derive(Default)]
pub struct Line {
    input: Vec<u8>,
    from: Option<Visit>,
    to: Option<Visit>,
    out: Vec<u8>,
    sent: usize,
}

impl Line {
    pub fn take(&mut self, bytes: &[u8]) { self.input.extend_from_slice(bytes); }

    /// The next message that is there. After an error nothing on the line can be trusted.
    pub fn heard(&mut self) -> Result<Option<Heard>, DecodeError> {
        while let Some((tag, len)) = wire::peek(&self.input)? {
            let frame: Vec<u8> = self.input.drain(..len).collect();
            if !(15..=17).contains(&tag) {
                return self.from.map(|visit| Some(Heard::Frame(visit, frame))).ok_or(DecodeError::BadValue);
            }
            match wire::decode(&frame)? {
                Some((Message::Ask { version, key, name }, _)) => return Ok(Some(Heard::Ask { version, key, name })),
                Some((Message::Answer { version, key, looks, drawings }, _)) => return Ok(Some(Heard::Answer { version, key, looks, drawings })),
                Some((Message::On { own, visit, drawing }, _)) => self.from = Some(Visit { mine: !own, visit, drawing }),
                _ => return Err(DecodeError::BadValue),
            }
        }
        Ok(None)
    }

    pub fn say(&mut self, message: &Message) {
        self.out.extend(wire::encode(message).expect("names and lists are cut to what fits"));
    }

    /// Where the session of `visit` sends its frames. The last ones go however much waits (`force`).
    pub fn channel(&mut self, visit: Visit, force: bool) -> Channel<'_> { Channel { line: self, visit, left: TURN, force } }

    /// What the network has not taken yet.
    pub fn unsent(&self) -> &[u8] { &self.out[self.sent..] }
    pub fn sent(&mut self, bytes: usize) {
        self.sent += bytes;
        if self.sent == self.out.len() { self.out.clear(); self.sent = 0; }
        else if self.sent > ROOM { self.out.drain(..self.sent); self.sent = 0; }
    }
}

pub struct Channel<'a> { line: &'a mut Line, visit: Visit, left: usize, force: bool }
impl Transport for Channel<'_> {
    type Error = Infallible;
    /// `bytes` is one whole frame, and is taken whole or not at all.
    fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, SendError<Infallible>> {
        if !self.force && (self.left == 0 || self.line.unsent().len() >= ROOM) { return Err(SendError::WouldBlock); }
        if self.line.to != Some(self.visit) {
            let Visit { mine, visit, drawing } = self.visit;
            self.line.say(&Message::On { own: mine, visit, drawing });
            self.line.to = Some(self.visit);
        }
        self.line.out.extend_from_slice(bytes);
        self.left = self.left.saturating_sub(bytes.len());
        Ok(bytes.len())
    }
}
