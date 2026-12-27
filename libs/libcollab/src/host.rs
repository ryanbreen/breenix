//! Transport-independent host sequencing for collaboration sessions.
extern crate alloc;
use crate::{wire::{self, DrawOp, Message, Presence, Sight}, Live};
use alloc::{collections::BTreeMap, vec::Vec};

/// The two sides of a session speak the same version, or the host refuses the join. Version 2 is
/// for the pointers and the textures, version 3 for text and the hand that pulls, version 4 for
/// lines of any width, polygons, and filled shapes, version 5 for a drawing that knows its things, version 6 for
/// templates of one's own, and version 7 for a drawing without an end. Version 8 is for any number of drawings, each with
/// a session of its own, on one connection between two computers (`crate::line`).
pub const VERSION: u16 = 8;

/// Why a join with version `theirs` is refused, for its user to read.
pub fn version_refusal(theirs: u16) -> Option<&'static [u8]> {
    match theirs.cmp(&VERSION) {
        core::cmp::Ordering::Equal => None,
        core::cmp::Ordering::Less => Some(b"this session needs the newer Gus Kit"),
        core::cmp::Ordering::Greater => Some(b"the host needs the newer Gus Kit"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Apply(Message),
    PeerJoined { peer: u8, name: Vec<u8> },
    PeerLeft { peer: u8, reason: Vec<u8> },
    Refused { local: u32, reason: Vec<u8> },
    Presence { peer: u8, presence: Presence },
    Close { conn: u32, reason: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Frame { conn: u32, data: Vec<u8> },
    Event(Event),
    Sync { conn: u32 },
    /// A `Presence` frame of `peer`, in place of an older one that `conn` has not been sent.
    Presence { conn: u32, peer: u8, data: Vec<u8> },
    /// `conn` has taken a presence of `peer`.
    Seen { conn: u32, peer: u8 },
}

struct Connection {
    peer: Option<u8>,
    name: Vec<u8>,
    next_local: u64,
    input: Vec<u8>,
}

/// Owns protocol state only; callers send frames and perform requested closes.
pub struct HostCore {
    /// Where the host looks, for whoever joins to begin there.
    pub sight: Sight,
    connections: BTreeMap<u32, Connection>,
    global: u64,
    host_local: u32,
    base: Vec<u8>,
    log: Vec<Message>,
    live: Live,
    next_peer: u16,
    session_name: Option<Vec<u8>>,
}

impl Default for HostCore {
    fn default() -> Self { Self::with_drawing(Vec::new()) }
}
impl HostCore {
    pub fn with_drawing(base: Vec<u8>) -> Self {
        assert!(u32::try_from(base.len()).is_ok(), "canvas too large");
        Self {
            sight: Sight::default(),
            connections: BTreeMap::new(),
            global: 0,
            host_local: 0,
            base,
            log: Vec::new(),
            live: Live::default(),
            next_peer: 1,
            session_name: None,
        }
    }

    /// Socket sessions defer snapshot and log production to their bounded queues.
    pub fn session(base: Vec<u8>, name: Vec<u8>) -> Self {
        let mut host = Self::with_drawing(base);
        host.session_name = Some(name);
        host
    }

    pub fn base(&self) -> &[u8] {
        &self.base
    }

    pub fn log(&self) -> &[Message] {
        &self.log
    }

    pub fn connect(&mut self, conn: u32) -> Vec<Output> {
        self.connections.entry(conn).or_insert_with(|| Connection {
            peer: None,
            name: Vec::new(),
            next_local: 1,
            input: Vec::new(),
        });
        Vec::new()
    }

    pub fn bytes(&mut self, conn: u32, data: &[u8]) -> Vec<Output> {
        let mut out = Vec::new();
        let Some(c) = self.connections.get_mut(&conn) else {
            return out;
        };
        c.input.extend_from_slice(data);
        loop {
            let decoded = match self.connections.get(&conn) {
                Some(c) => wire::decode(&c.input),
                None => break,
            };
            match decoded {
                Ok(Some((message, used))) => {
                    self.connections.get_mut(&conn).unwrap().input.drain(..used);
                    self.message(conn, message, &mut out);
                }
                Ok(None) => break,
                Err(_) => {
                    self.disconnect(conn, b"decode", true, &mut out);
                    break;
                }
            }
        }
        out
    }

    /// The host closes the drawing: everybody hears so, behind all that was drawn, and keeps what is there.
    pub fn end(&mut self) -> Vec<Output> {
        let mut out = Vec::new();
        for conn in self.connections.keys().copied().collect::<Vec<_>>() {
            Self::frame(conn, Message::Bye, &mut out);
            self.disconnect(conn, b"disconnected", true, &mut out);
        }
        out
    }

    pub fn close(&mut self, conn: u32) -> Vec<Output> {
        let mut out = Vec::new();
        self.disconnect(conn, b"disconnected", false, &mut out);
        out
    }

    pub fn close_with_reason(&mut self, conn: u32, reason: &[u8]) -> Vec<Output> {
        let mut out = Vec::new();
        self.disconnect(conn, reason, false, &mut out);
        out
    }

    pub fn submit(&mut self, op: DrawOp) -> Vec<Output> {
        let mut out = Vec::new();
        self.host_local = self
            .host_local
            .checked_add(1)
            .expect("host local sequence exhausted");
        if let Some(reason) = self.refusal(0, &op) {
            out.push(Output::Event(Event::Refused {
                local: self.host_local,
                reason: reason.to_vec(),
            }));
        } else {
            self.admit(0, self.host_local, op, &mut out);
        }
        out
    }

    /// Tell everybody where the host's user points. Nothing of it is kept.
    pub fn presence(&self, presence: Presence) -> Vec<Output> {
        let mut out = Vec::new();
        self.show(None, 0, presence, &mut out);
        out
    }

    /// Send `peer`'s presence to everybody but its own connection.
    fn show(&self, from: Option<u32>, peer: u8, presence: Presence, out: &mut Vec<Output>) {
        let data = wire::encode(&Message::Presence { peer, presence }).expect("bounded presence");
        for (&conn, c) in &self.connections {
            if Some(conn) != from && c.peer.is_some() {
                out.push(Output::Presence { conn, peer, data: data.clone() });
            }
        }
    }

    fn message(&mut self, conn: u32, message: Message, out: &mut Vec<Output>) {
        let peer = self.connections[&conn].peer;
        match (peer, message) {
            (None, Message::Hello { version, name }) => {
                let reason = if let Some(reason) = version_refusal(version) {
                    Some(reason)
                } else if self
                    .connections
                    .values()
                    .filter(|c| c.peer.is_some())
                    .count()
                    >= 15
                    || self.next_peer >= u16::from(wire::BEFORE)
                {
                    Some(&b"full"[..])
                } else {
                    None
                };
                if let Some(reason) = reason {
                    Self::frame(
                        conn,
                        Message::JoinRefused {
                            reason: reason.to_vec(),
                        },
                        out,
                    );
                    self.disconnect(conn, reason, true, out);
                    return;
                }
                let peer = self.next_peer as u8;
                self.next_peer += 1;
                self.connections.get_mut(&conn).unwrap().peer = Some(peer);
                Self::frame(
                    conn,
                    Message::Welcome {
                        peer,
                        sight: self.sight,
                        bytes: self.base.len() as u32,
                    },
                    out,
                );
                self.connections.get_mut(&conn).unwrap().name = name.clone();
                if let Some(host_name) = &self.session_name {
                    out.push(Output::Sync { conn });
                    Self::frame(
                        conn,
                        Message::PeerJoined {
                            peer: 0,
                            name: host_name.clone(),
                        },
                        out,
                    );
                    for (&other, c) in &self.connections {
                        if other != conn {
                            if let Some(id) = c.peer {
                                Self::frame(
                                    conn,
                                    Message::PeerJoined {
                                        peer: id,
                                        name: c.name.clone(),
                                    },
                                    out,
                                );
                            }
                        }
                    }
                } else {
                    for (index, chunk) in self.base.chunks(65531).enumerate() {
                        Self::frame(
                            conn,
                            Message::SyncChunk {
                                offset: (index * 65531) as u32,
                                data: chunk.to_vec(),
                            },
                            out,
                        );
                    }
                    for entry in &self.log {
                        Self::frame(conn, entry.clone(), out);
                    }
                    Self::frame(conn, Message::SyncEnd, out);
                }
                out.push(Output::Event(Event::PeerJoined {
                    peer,
                    name: name.clone(),
                }));
                self.broadcast_except(conn, Message::PeerJoined { peer, name }, out);
            }
            (Some(peer), Message::Op { local, op }) => {
                let c = self.connections.get_mut(&conn).unwrap();
                if u64::from(local) != c.next_local {
                    self.disconnect(conn, b"sequence", true, out);
                } else {
                    c.next_local += 1;
                    if let Some(reason) = self.refusal(peer, &op) {
                        Self::frame(
                            conn,
                            Message::Refused {
                                local,
                                reason: reason.to_vec(),
                            },
                            out,
                        );
                    } else {
                        let global = self
                            .global
                            .checked_add(1)
                            .expect("global sequence exhausted");
                        Self::frame(conn, Message::Ack { local, global }, out);
                        self.admit(peer, local, op, out);
                    }
                }
            }
            (Some(peer), Message::Presence { presence, .. }) => {
                Self::frame(conn, Message::Seen { peer }, out);
                if presence.valid() {
                    self.show(Some(conn), peer, presence.clone(), out);
                    out.push(Output::Event(Event::Presence { peer, presence }));
                }
            }
            (Some(_), Message::Seen { peer }) => out.push(Output::Seen { conn, peer }),
            (Some(_), Message::Bye) => self.disconnect(conn, b"disconnected", true, out),
            _ => self.disconnect(conn, b"protocol", true, out),
        }
    }

    fn admit(&mut self, peer: u8, local: u32, op: DrawOp, out: &mut Vec<Output>) {
        self.global = self
            .global
            .checked_add(1)
            .expect("global sequence exhausted");
        let message = Message::Apply {
            global: self.global,
            peer,
            local,
            op,
        };
        self.log.push(message.clone());
        let undone = self.live.take(&self.log);
        crate::forget(&mut self.log, &undone);
        for (&conn, c) in &self.connections {
            if c.peer.is_some() {
                Self::frame(conn, message.clone(), out);
            }
        }
        out.push(Output::Event(Event::Apply(message)));
    }

    fn disconnect(&mut self, conn: u32, reason: &[u8], request_close: bool, out: &mut Vec<Output>) {
        if let Some(c) = self.connections.remove(&conn) {
            if request_close {
                out.push(Output::Event(Event::Close {
                    conn,
                    reason: reason.to_vec(),
                }));
            }
            if let Some(peer) = c.peer {
                out.push(Output::Event(Event::PeerLeft {
                    peer,
                    reason: reason.to_vec(),
                }));
                self.broadcast_except(
                    conn,
                    Message::PeerLeft {
                        peer,
                        reason: reason.to_vec(),
                    },
                    out,
                );
            }
        }
    }

    fn broadcast_except(&self, except: u32, message: Message, out: &mut Vec<Output>) {
        for (&conn, c) in &self.connections {
            if conn != except && c.peer.is_some() {
                Self::frame(conn, message.clone(), out);
            }
        }
    }

    fn frame(conn: u32, message: Message, out: &mut Vec<Output>) {
        out.push(Output::Frame {
            conn,
            data: wire::encode(&message).expect("host message fits frame"),
        });
    }

    fn refusal(&self, peer: u8, op: &DrawOp) -> Option<&'static [u8]> {
        if !op.valid() {
            return Some(b"invalid-coords");
        }
        if *op == DrawOp::Undo && self.live.depth(peer) == 0 {
            return Some(b"nothing-to-undo");
        }
        None
    }
}
