//! Bounded per-connection output, independent of the socket implementation.
use crate::wire::{self, Message};
use alloc::{
    collections::{BTreeMap, VecDeque},
    vec::Vec,
};

/// What waits for a connection at most: the largest template (`wire::MAX_PUT`), which goes out all at once, and room.
pub const QUEUE_LIMIT: usize = 16 << 20;
pub const SYNC_LOW_WATER: usize = 256 * 1024;
const CHUNK: usize = 65531;

#[derive(Debug, PartialEq, Eq)]
pub enum SendError<E> {
    WouldBlock,
    Other(E),
}

pub trait Transport {
    type Error;
    fn send(&mut self, conn: u32, bytes: &[u8]) -> Result<usize, SendError<Self::Error>>;
}

#[derive(Default)]
struct Connection {
    frames: VecDeque<Vec<u8>>,
    offset: usize,
    len: usize,
    closed: bool,
    sync: Option<Sync>,
    presence: BTreeMap<u8, Latest>,
}
impl Connection {
    /// Whose presence can go now: behind everything of the drawing.
    fn next_presence(&self) -> Option<u8> {
        if self.closed || self.sync.is_some() || !self.frames.is_empty() {
            return None;
        }
        self.presence.iter().find(|(_, p)| p.frame.is_some() && p.flying < FLYING).map(|(&peer, _)| peer)
    }
}

/// How far the drawing so far has gone to somebody who joins: its picture, and then the log.
struct Sync {
    canvas: Vec<u8>,
    offset: usize,
    entry: usize,
}

/// The newest unsent presence of one person, and how many were sent and not yet answered.
#[derive(Default)]
struct Latest {
    frame: Option<Vec<u8>>,
    flying: u8,
}
/// The presences of one person on the way to a connection. A slow network has these at most in
/// front of a stroke, and drops the others.
const FLYING: u8 = 2;

#[derive(Default)]
pub struct OutputQueues {
    connections: BTreeMap<u32, Connection>,
}
impl OutputQueues {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn connect(&mut self, conn: u32) {
        self.connections.entry(conn).or_default();
    }
    pub fn remove(&mut self, conn: u32) {
        self.connections.remove(&conn);
    }
    pub fn queued(&self, conn: u32) -> usize {
        self.connections.get(&conn).map_or(0, |c| c.len)
    }
    pub fn wants_write(&self, conn: u32) -> bool {
        self.queued(conn) != 0
            || self.connections.get(&conn).is_some_and(|c| c.next_presence().is_some())
    }
    /// Send `frame` when nothing of the drawing waits, unless a newer one of `peer` comes first.
    pub fn presence(&mut self, conn: u32, peer: u8, frame: Vec<u8>) {
        if let Some(c) = self.connections.get_mut(&conn) {
            c.presence.entry(peer).or_default().frame = Some(frame);
        }
    }
    /// `conn` answered a presence of `peer`.
    pub fn seen(&mut self, conn: u32, peer: u8) {
        if let Some(p) = self.connections.get_mut(&conn).and_then(|c| c.presence.get_mut(&peer)) {
            p.flying = p.flying.saturating_sub(1);
        }
    }
    /// `peer` left: nobody is told where they pointed.
    pub fn forget(&mut self, peer: u8) {
        for c in self.connections.values_mut() {
            c.presence.remove(&peer);
        }
    }
    pub fn close_reason(&self, conn: u32) -> Option<&'static [u8]> {
        self.connections
            .get(&conn)
            .filter(|c| c.closed)
            .map(|_| &b"queue-full"[..])
    }
    pub fn enqueue(&mut self, conn: u32, frame: &[u8]) -> Result<(), &'static [u8]> {
        let c = self
            .connections
            .get_mut(&conn)
            .ok_or(&b"disconnected"[..])?;
        if c.closed {
            return Err(b"queue-full");
        }
        if frame.len() > QUEUE_LIMIT - c.len {
            c.closed = true;
            c.frames.clear();
            c.len = 0;
            c.offset = 0;
            c.sync = None;
            return Err(b"queue-full");
        }
        if !frame.is_empty() {
            c.frames.push_back(frame.to_vec());
            c.len += frame.len();
        }
        Ok(())
    }
    pub fn start_sync(&mut self, conn: u32, canvas: Vec<u8>) -> Result<(), &'static [u8]> {
        if canvas.len() > u32::MAX as usize {
            return Err(b"canvas-too-large");
        }
        let c = self
            .connections
            .get_mut(&conn)
            .ok_or(&b"disconnected"[..])?;
        if c.closed {
            return Err(b"queue-full");
        }
        if c.sync.is_some() {
            return Err(b"sync-in-progress");
        }
        c.sync = Some(Sync { canvas, offset: 0, entry: 0 });
        Ok(())
    }
    pub fn syncing(&self, conn: u32) -> bool {
        self.connections
            .get(&conn)
            .is_some_and(|c| c.sync.is_some())
    }
    /// Queue what comes next of the canvas that `start_sync` took, then of the host's `log`, which can
    /// have grown since the last call, and then the `SyncEnd` that says that all of it is there.
    pub fn fill_sync(&mut self, conn: u32, log: &[Message]) -> Result<(), &'static [u8]> {
        while self.queued(conn) < SYNC_LOW_WATER {
            let c = self
                .connections
                .get_mut(&conn)
                .ok_or(&b"disconnected"[..])?;
            if c.closed {
                return Err(b"queue-full");
            }
            let Some(sync) = c.sync.as_mut() else {
                break;
            };
            let frame = if sync.offset < sync.canvas.len() {
                let end = (sync.offset + CHUNK).min(sync.canvas.len());
                let chunk = Message::SyncChunk {
                    offset: sync.offset as u32,
                    data: sync.canvas[sync.offset..end].to_vec(),
                };
                sync.offset = end;
                wire::encode(&chunk)
            } else if let Some(entry) = log.get(sync.entry) {
                sync.entry += 1;
                wire::encode(entry)
            } else {
                c.sync = None;
                wire::encode(&Message::SyncEnd)
            }
            .expect("a chunk, and what the host admitted, fit");
            self.enqueue(conn, &frame)?;
        }
        Ok(())
    }
    pub fn flush<T: Transport>(
        &mut self,
        conn: u32,
        transport: &mut T,
    ) -> Result<(), SendError<T::Error>> {
        let Some(c) = self.connections.get_mut(&conn) else {
            return Ok(());
        };
        while let Some(frame) = c.frames.front() {
            match transport.send(conn, &frame[c.offset..]) {
                Ok(0) | Err(SendError::WouldBlock) => break,
                Ok(n) => {
                    assert!(n <= frame.len() - c.offset, "transport sent beyond buffer");
                    c.offset += n;
                    c.len -= n;
                    if c.offset == frame.len() {
                        c.frames.pop_front();
                        c.offset = 0;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        while let Some(peer) = c.next_presence() {
            let latest = c.presence.get_mut(&peer).expect("found above");
            let frame = latest.frame.take().expect("found above");
            match transport.send(conn, &frame) {
                Ok(0) | Err(SendError::WouldBlock) => {
                    latest.frame = Some(frame);
                    break;
                }
                Ok(n) => {
                    latest.flying += 1;
                    if n < frame.len() {
                        // The rest of a frame that began goes before anything else.
                        c.len = frame.len() - n;
                        c.offset = n;
                        c.frames.push_back(frame);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
