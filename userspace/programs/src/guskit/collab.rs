//! Gus Kit's sequenced canvas and bounded session driver.
use super::{canvas::{shape::{self, Style}, textures::{edge, Paint}, Point}, scene::Drawing};
use libcollab::{
    host::{Event, HostCore, Output, VERSION},
    peer::{PeerCore, Response},
    queue::{OutputQueues, Transport},
    sheets::{self, Sheets},
    wire::{self, DrawOp, Id, Look, Message, Picture, Presence, Rest, MAX_POINTS},
    Live,
};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The most bytes that a host's drawing takes on its way here.
const MAX_DRAWING: u32 = 96 << 20;
/// How many operations lie between two drawings that an undo can begin from, and how many of those are kept.
const STEP: usize = 128;
const KEPT: usize = 6;

pub struct Model {
    pub role: &'static str,
    pub name: String,
    pub peers: BTreeMap<u8, String>,
    /// Where the others point and what they are drawing, by the newest each of them sent.
    pub pointers: BTreeMap<u8, Presence>,
    /// Whose `pointers` came since the app last took them.
    pub moved: BTreeSet<u8>,
    pub state: &'static str,
    pub reason: Option<String>,
    /// Whether all of the drawing was here once, also when the session has ended since.
    pub complete: bool,
    pub submitted: Vec<u32>,
    pub peer: PeerCore,
    pub canvas: Drawing,
    /// The drawing after so many entries of the log, the last ones of each `STEP`.
    marks: VecDeque<(usize, Drawing)>,
    pub status: String,
    pub id: Option<u8>,
    /// Who began a new drawing, and the one before it, for the app to keep: each one since the app last took
    /// them, for several can come at once.
    pub cleared: Vec<(u8, Drawing)>,
    /// Which drawing the operations so far were for, as the host tells it.
    sheets: Sheets,
    /// `whole`, where it is not `canvas`, until either changes.
    ahead: OnceCell<Option<Drawing>>,
    picture: Picture,
    /// How many bytes of the host's drawing come.
    bytes: u32,
}
impl Model {
    fn new(role: &'static str, name: &str, canvas: Drawing) -> Self {
        Self {
            role,
            name: name.into(),
            peers: BTreeMap::new(),
            pointers: BTreeMap::new(),
            moved: BTreeSet::new(),
            state: if role == "host" {
                "connected"
            } else {
                "connecting"
            },
            reason: None,
            complete: role == "host",
            submitted: Vec::new(),
            peer: PeerCore::new(),
            picture: Picture(canvas.picture()),
            canvas,
            marks: VecDeque::new(),
            status: String::new(),
            id: if role == "host" { Some(0) } else { None },
            cleared: Vec::new(),
            sheets: Sheets::default(),
            ahead: OnceCell::new(),
            bytes: 0,
        }
    }
    pub fn width(&self) -> usize {
        self.picture.0.w as usize
    }
    pub fn height(&self) -> usize {
        self.picture.0.h as usize
    }
    fn receive(&mut self, msg: Message) -> Result<(), &'static str> {
        match &msg {
            Message::Welcome { peer, corner, width, height, bytes } => {
                // A drawing that is there keeps its size.
                if self.state != "connecting" { return Err("protocol"); }
                if *width == 0 || *height == 0 || *width as usize > super::dimensions::MAX_WIDTH || *height as usize > super::dimensions::MAX_HEIGHT || *bytes > MAX_DRAWING {
                    return Err("canvas-size");
                }
                self.id = Some(*peer);
                self.picture = Picture::new(*corner, *width, *height);
                self.bytes = *bytes;
                self.state = "syncing";
            }
            Message::SyncChunk { offset, data } => {
                if *offset as usize + data.len() > self.bytes as usize {
                    return Err("canvas-size");
                }
            }
            Message::SyncEnd => {
                self.state = "connected";
            }
            Message::PeerJoined { peer, name } => {
                if Some(*peer) != self.id {
                    self.peers
                        .insert(*peer, String::from_utf8_lossy(name).into_owned());
                }
            }
            // It is no part of the drawing, so the log below never has it.
            Message::Presence { peer, presence } => {
                if self.peers.contains_key(peer) && self.picture.takes_presence(presence) {
                    self.pointers.insert(*peer, presence.clone());
                    self.moved.insert(*peer);
                }
                return Ok(());
            }
            Message::PeerLeft { peer, .. } => {
                self.pointers.remove(peer);
                let name = self
                    .peers
                    .remove(peer)
                    .unwrap_or_else(|| format!("Peer {peer}"));
                self.status = format!("{name} left");
            }
            Message::JoinRefused { reason } => {
                let reason = String::from_utf8_lossy(reason);
                // All that a host with the first version says.
                self.disconnect(if reason == "version" { "the host needs the newer Gus Kit" } else { &reason });
                return Ok(());
            }
            Message::Bye => {
                self.disconnect("disconnected");
                return Ok(());
            }
            Message::Refused { local, reason } if reason == sheets::REPLACED => {
                let op = self.peer.submission(*local).and_then(|s| s.op.as_ref());
                if let (Some(me), Some(op)) = (self.id, op) { self.sheets.takes(me, op); }
            }
            _ => {}
        }
        let apply = match &msg { Message::Apply { peer, local, op, .. } => Some((Id { peer: *peer, local: *local }, op.clone())), _ => None };
        let end = msg == Message::SyncEnd;
        self.ahead.take();
        let undone = self.peer.receive(msg).map_err(|_| "protocol")?;
        // The drawing that a new one replaces, with what this user did to it that the host will not take any more.
        let mut old = None;
        if let Some((Id { peer, .. }, op)) = &apply {
            let clears = *op == DrawOp::Clear && self.state != "syncing";
            let sent = if clears && Some(*peer) != self.id { self.waiting() } else { Vec::new() };
            self.sheets.takes(*peer, op);
            if clears {
                let taken: BTreeSet<u32> = self.waiting().into_iter().map(|(local, _)| local).collect();
                let mut before = self.canvas.clone();
                // The host still takes a change of a thing, but by then the thing is gone.
                for (local, op) in sent.iter().filter(|(local, op)| !taken.contains(local) || matches!(op, DrawOp::Change { .. })) { before.act(self.mine(*local), op); }
                old = Some((*peer, before));
            }
        }
        if self.state == "syncing" {
            // It is drawn once, when all of it is here.
        } else if end {
            self.canvas = self.drawn(self.peer.log(), self.peer.live(), 0).ok_or("protocol")?;
            self.complete = true;
        } else if let Some(&first) = undone.first() {
            // What was drawn after it and stays is drawn again.
            while self.marks.back().is_some_and(|mark| mark.0 > first) { self.marks.pop_back(); }
            self.canvas = self.drawn(self.peer.log(), self.peer.live(), first).ok_or("protocol")?;
        } else if let Some((id, op)) = apply {
            self.cleared.extend(old);
            self.canvas.act(id, &op);
            let done = self.peer.log().len();
            if done.is_multiple_of(STEP) {
                self.marks.push_back((done, self.canvas.clone()));
                if self.marks.len() > KEPT { self.marks.pop_front(); }
            }
        }
        Ok(())
    }
    fn mine(&self, local: u32) -> Id { Id { peer: self.id.unwrap_or(0), local } }
    /// The drawing that a log leaves, where nothing changed before the entry `from`.
    fn drawn(&self, log: &[Message], live: &Live, from: usize) -> Option<Drawing> {
        let (done, mut drawing) = match self.marks.iter().rev().find(|mark| mark.0 <= from) {
            Some((done, drawing)) => (*done, drawing.clone()),
            None => (0, Drawing::from_bytes(self.width(), self.height(), self.peer.base(), None)?),
        };
        let places = live.places();
        for &at in &places[places.partition_point(|&at| at < done)..] {
            if let Message::Apply { peer, local, op, .. } = &log[at] { drawing.act(Id { peer: *peer, local: *local }, op); }
        }
        Some(drawing)
    }
    /// The drawing with all that this user did, also what has not come back from the host yet: what a
    /// save writes, and what would be lost with the session.
    pub fn whole(&self) -> &Drawing { self.ahead.get_or_init(|| self.with_waiting()).as_ref().unwrap_or(&self.canvas) }
    fn with_waiting(&self) -> Option<Drawing> {
        let waiting = self.waiting();
        if waiting.is_empty() { return None; }
        if waiting.iter().any(|(_, op)| *op == DrawOp::Undo) {
            let (mut log, mut live) = (self.peer.log().to_vec(), self.peer.live().clone());
            let mut from = log.len();
            for (local, op) in waiting {
                log.push(Message::Apply { global: log.len() as u64 + 1, peer: self.id?, local, op });
                from = live.take(&log).first().copied().unwrap_or(from).min(from);
            }
            return self.drawn(&log, &live, from);
        }
        let mut canvas = self.canvas.clone();
        for (local, op) in waiting { canvas.act(self.mine(local), &op); }
        Some(canvas)
    }
    /// What this user did that the host has not answered yet, without what it will refuse: the rest of what
    /// was for a drawing that somebody replaced.
    fn waiting(&self) -> Vec<(u32, DrawOp)> {
        let (me, mut sheets) = (self.id.unwrap_or(0), self.sheets.clone());
        self.peer.waiting().into_iter().filter(|(_, op)| sheets.takes(me, op)).map(|(local, op)| (local, op.clone())).collect()
    }
    /// Whether the host has not answered an operation of this user's yet.
    pub fn is_waiting(&self, local: u32) -> bool { self.peer.submission(local).is_some_and(|s| s.op.is_some()) }
    /// Whether this user began a new drawing that the host has not cleared for yet.
    pub fn begins(&self) -> bool { self.peer.waiting().iter().any(|(_, op)| **op == DrawOp::Clear) }
    pub fn undo_depth(&self) -> usize { self.id.map_or(0, |id| self.peer.live().depth(id)) }
    fn disconnect(&mut self, reason: &str) {
        self.state = "disconnected";
        self.reason = Some(reason.into());
        self.status = match reason {
            "disconnected" => "The session has ended".into(),
            reason => format!("The session has ended: {}", plain(reason)),
        };
        self.pointers.clear();
        // The host will not answer any more, and the drawing is this user's own now.
        let waiting = self.waiting();
        self.ahead.take();
        self.peer.disconnect();
        for (local, op) in waiting { self.log_alone(local, op); }
    }
    /// Once the session has ended, put an operation of this user's in the log, as the host did before: so
    /// it is drawn, and an undo takes it back.
    fn log_alone(&mut self, local: u32, op: DrawOp) {
        let global = self.peer.log().len() as u64 + 1;
        // A join that ended before the host's drawing came has nothing to draw again, and stays as it is.
        let _ = self.receive(Message::Apply { global, peer: self.id.unwrap_or(0), local, op });
    }
}

/// Why a session ended, for its user to read. What a host says in a sentence of its own stays as it is.
pub fn plain(reason: &str) -> &str {
    match reason {
        "disconnected" => "the host closed it",
        "receive" | "send" => "the connection broke",
        "decode" | "protocol" | "sequence" | "canvas-size" => "the other side sent something this Gus Kit does not know",
        "queue-full" => "the network is too slow for it",
        "full" => "it has no room for another person",
        reason => reason,
    }
}

/// A stroke in progress as it travels: a shape is its two ends or its corners, and one with more points than a
/// message carries leaves some out.
pub fn in_progress(tool: usize, points: &[Point]) -> Vec<Point> {
    let Some((&last, path)) = points.split_last() else { return Vec::new() };
    let step = if (2..=5).contains(&tool) { path.len().max(1) } else { points.len().div_ceil(MAX_POINTS - 1) };
    path.iter().step_by(step).chain([&last]).copied().collect()
}
/// How a shape in a style looks, or a stroke, which has none.
pub fn look(width: i32, style: Style, paint: Paint) -> Look {
    let (line, inside) = match style {
        Style::Outline => (Some(paint), None),
        Style::Filled => (None, Some(paint)),
        Style::Both => (Some(Paint::plain(edge(paint))), Some(paint)),
    };
    Look { width: width as u8, line: line.map(Into::into), inside: inside.map(Into::into), edge: None }
}
/// The operations that put all of a drawing on another one's paper, with its things or `as_paper` alone, or none if it
/// is too large for that.
pub fn whole(drawing: &Drawing, as_paper: bool) -> Vec<DrawOp> {
    let bytes = drawing.to_bytes(None);
    if bytes.len() > wire::MAX_PUT { return Vec::new(); }
    let parts = bytes.chunks(wire::MAX_PART);
    let last = parts.len() - 1;
    let rest = |part: u32| if part as usize != last { Rest::More } else if as_paper { Rest::Paper } else { Rest::Things };
    parts.zip(0..).map(|(bytes, part)| DrawOp::Put { gesture: 0, part, rest: rest(part), bytes: bytes.into() }).collect()
}
/// The operations of a finished gesture: one, unless a stroke has more points than an operation carries. The session
/// gives them their gesture.
pub fn stroke(tool: usize, width: i32, style: Style, paint: Paint, points: &[Point]) -> Vec<DrawOp> {
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else { return Vec::new() };
    let tool_number = tool as u8;
    match tool {
        shape::LINE | shape::RECTANGLE | shape::CIRCLE | shape::POLYGON => {
            let points = if tool == shape::POLYGON { points.into() } else { [first, last].into() };
            vec![DrawOp::Shape { gesture: 0, tool: tool_number, look: look(width, if tool == shape::LINE { Style::Outline } else { style }, paint), points }]
        }
        // A fill is at its press.
        5 => vec![DrawOp::Fill { gesture: 0, at: first, paint: paint.into() }],
        _ => {
            let rubs = tool == 6;
            let look = look(width, Style::Outline, if rubs { Paint::plain([255; 3]) } else { paint });
            // The parts of a stroke become one thing, and what is erased starts again where it was.
            let step = if rubs { MAX_POINTS - 1 } else { MAX_POINTS };
            (0..points.len()).step_by(step).filter(|&from| !rubs || from == 0 || from + 1 < points.len()).enumerate().map(|(part, from)| {
                let to = points.len().min(from + MAX_POINTS);
                DrawOp::Stroke { gesture: 0, part: if rubs { 0 } else { part as u32 }, tool: tool_number, look, points: points[from..to].into() }
            }).collect()
        }
    }
}

pub struct Core {
    pub model: Model,
    pub queues: OutputQueues,
    host: Option<HostCore>,
    input: Vec<u8>,
    /// How many bytes came, over all connections.
    pub arrived: usize,
    pub closing: BTreeSet<u32>,
}
impl Core {
    pub fn host(name: &str, mut canvas: Drawing) -> Self {
        // A guest numbers the things of the drawing that it gets in the same way.
        canvas.settle();
        let base = canvas.to_bytes(None);
        let host = HostCore::session(Picture(canvas.picture()), base.clone(), name.as_bytes().to_vec());
        let mut model = Model::new("host", name, canvas);
        model.bytes = base.len() as u32;
        let mut core = Self {
            model,
            queues: OutputQueues::new(),
            host: Some(host),
            input: Vec::new(),
            arrived: 0,
            closing: BTreeSet::new(),
        };
        core.model
            .receive(Message::SyncChunk {
                offset: 0,
                data: base,
            })
            .expect("host base");
        core
    }
    pub fn join(name: &str) -> Self {
        let mut queues = OutputQueues::new();
        queues.connect(1);
        queues
            .enqueue(
                1,
                &wire::encode(&Message::Hello {
                    version: VERSION,
                    name: name.as_bytes().to_vec(),
                })
                .expect("bounded name"),
            )
            .expect("empty queue");
        Self {
            model: Model::new("peer", name, Drawing::new(800, 424)),
            queues,
            host: None,
            input: Vec::new(),
            arrived: 0,
            closing: BTreeSet::new(),
        }
    }
    pub fn connect(&mut self, conn: u32) {
        self.queues.connect(conn);
        if let Some(host) = &mut self.host {
            host.connect(conn);
        }
    }
    pub fn submit_stroke(&mut self, ops: Vec<DrawOp>) {
        let gesture = self.model.submitted.len() as u32 + 1;
        for op in ops { self.submit(op.of(gesture)); }
    }
    /// Begin a new drawing with a picture on it, or with none. Whoever begins one at the same moment, everybody
    /// gets one of the two whole.
    pub fn begin(&mut self, picture: Vec<DrawOp>) {
        self.submit(DrawOp::Clear);
        // A host clears at once, and its app has kept what it cleared.
        if self.host.is_some() { self.model.cleared.pop(); }
        if picture.is_empty() { return; }
        self.submit_stroke([DrawOp::Begin { gesture: 0 }].into_iter().chain(picture).collect());
    }
    pub fn submit(&mut self, op: DrawOp) -> u32 {
        let id = self.model.peer.submit(op.clone());
        self.model.submitted.push(id);
        self.model.ahead.take();
        if self.model.state == "disconnected" {
            // Nobody else has this drawing now.
            self.model
                .peer
                .receive(Message::Refused {
                    local: id,
                    reason: b"disconnected".to_vec(),
                })
                .expect("new submission");
            self.model.log_alone(id, op);
        } else if let Some(host) = &mut self.host {
            let out = host.submit(op);
            self.outputs(out);
        } else {
            self.enqueue(
                1,
                &wire::encode(&Message::Op { local: id, op }).expect("op fits"),
            );
        }
        id
    }
    /// Tell the others where this user points and what is being drawn. It goes when the network
    /// takes it, unless a newer one is there by then.
    pub fn show(&mut self, presence: Presence) {
        if let Some(host) = &self.host {
            let out = host.presence(presence);
            self.outputs(out);
        } else if let (Some(peer), "connected") = (self.model.id, self.model.state) {
            let frame = wire::encode(&Message::Presence { peer, presence }).expect("bounded presence");
            self.queues.presence(1, peer, frame);
        }
    }
    /// How much of the host's drawing is here, in percent, once its size is known. What was drawn in the session
    /// comes after it, so it is 100 only once the last message says that all is here.
    pub fn share(&self) -> Option<usize> {
        let model = &self.model;
        match model.state {
            "connecting" => None,
            "syncing" => Some(((model.peer.base().len() + self.input.len()) * 100 / model.bytes.max(1) as usize).min(99)),
            _ => Some(100),
        }
    }
    pub fn receive(&mut self, conn: u32, bytes: &[u8]) {
        self.arrived += bytes.len();
        if let Some(host) = &mut self.host {
            let out = host.bytes(conn, bytes);
            self.outputs(out);
        } else {
            self.input.extend_from_slice(bytes);
            loop {
                match wire::decode(&self.input) {
                    Ok(Some((msg, used))) => {
                        self.input.drain(..used);
                        match msg {
                            Message::Seen { peer } => self.queues.seen(conn, peer),
                            Message::Presence { peer, .. } => {
                                self.enqueue(conn, &wire::encode(&Message::Seen { peer }).expect("one byte"));
                            }
                            _ => {}
                        }
                        if let Err(reason) = self.model.receive(msg) {
                            self.closed(conn, reason);
                            break;
                        }
                        if self.model.state == "disconnected" {
                            self.queues.remove(conn);
                            self.closing.insert(conn);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        self.closed(conn, "decode");
                        break;
                    }
                }
            }
        }
    }
    fn outputs(&mut self, out: Vec<Output>) {
        let mut pending: VecDeque<_> = out.into();
        while let Some(output) = pending.pop_front() {
            match output {
                Output::Sync { conn } => {
                    let base = self.host.as_ref().unwrap().base().to_vec();
                    if let Err(reason) = self.queues.start_sync(conn, base) {
                        self.drop_connection(conn, reason, &mut pending);
                    }
                }
                Output::Frame { conn, data } => {
                    // Until the drawing so far is on its way, `flush` takes Apply from the log.
                    if self.queues.syncing(conn)
                        && matches!(wire::decode(&data), Ok(Some((Message::Apply { .. }, _))))
                    {
                        continue;
                    }
                    if let Err(reason) = self.queues.enqueue(conn, &data) {
                        self.drop_connection(conn, reason, &mut pending);
                    }
                }
                // Somebody who is still being sent the drawing is shown the pointers after it.
                Output::Presence { conn, peer, data } => {
                    if !self.queues.syncing(conn) {
                        self.queues.presence(conn, peer, data);
                    }
                }
                Output::Seen { conn, peer } => self.queues.seen(conn, peer),
                Output::Event(Event::Presence { peer, presence }) => {
                    self.model
                        .receive(Message::Presence { peer, presence })
                        .expect("checked presence");
                }
                Output::Event(Event::Apply(msg)) => {
                    if let Message::Apply {
                        peer: 0,
                        local,
                        global,
                        ..
                    } = &msg
                    {
                        self.model
                            .receive(Message::Ack {
                                local: *local,
                                global: *global,
                            })
                            .expect("host answer");
                    }
                    self.model.receive(msg).expect("host global order");
                }
                Output::Event(Event::Refused { local, reason }) => {
                    self.model
                        .receive(Message::Refused { local, reason })
                        .expect("host refusal");
                }
                Output::Event(Event::PeerJoined { peer, name }) => {
                    self.model
                        .receive(Message::PeerJoined { peer, name })
                        .expect("peer name");
                }
                Output::Event(Event::PeerLeft { peer, reason }) => {
                    self.queues.forget(peer);
                    self.model
                        .receive(Message::PeerLeft { peer, reason })
                        .expect("peer left");
                }
                Output::Event(Event::Close { conn, .. }) => {
                    if self.queues.syncing(conn) {
                        self.queues.remove(conn);
                    }
                    self.closing.insert(conn);
                }
            }
        }
    }
    fn drop_connection(&mut self, conn: u32, reason: &[u8], pending: &mut VecDeque<Output>) {
        self.queues.remove(conn);
        self.closing.insert(conn);
        if let Some(host) = &mut self.host {
            pending.extend(host.close_with_reason(conn, reason));
        }
    }
    fn enqueue(&mut self, conn: u32, bytes: &[u8]) {
        if let Err(reason) = self.queues.enqueue(conn, bytes) {
            self.closed(conn, &String::from_utf8_lossy(reason));
        }
    }
    pub fn closed(&mut self, conn: u32, reason: &str) {
        self.queues.remove(conn);
        self.closing.insert(conn);
        if let Some(host) = &mut self.host {
            let out = host.close_with_reason(conn, reason.as_bytes());
            self.outputs(out);
        } else if self.model.state != "disconnected" {
            self.model.disconnect(reason);
        }
    }
    pub fn pending(&self, conn: u32) -> bool {
        self.queues.wants_write(conn) || self.queues.syncing(conn)
    }
    pub fn flush<T: Transport>(&mut self, conn: u32, transport: &mut T) {
        let log = self.host.as_ref().map_or(&[][..], HostCore::log);
        match self.queues.fill_sync(conn, log) {
            Ok(()) => {}
            Err(b"queue-full") => return self.closed(conn, "queue-full"),
            // The connection is gone.
            Err(_) => return,
        }
        if self.queues.flush(conn, transport).is_err() {
            self.closed(conn, "send");
        }
    }
}

#[cfg(any(test, target_os = "breenix"))]
pub struct Session {
    pub core: Core,
    transport: libcollab::net::TcpTransport,
}
#[cfg(any(test, target_os = "breenix"))]
impl Session {
    pub fn host(
        address: [u8; 4],
        port: u16,
        name: &str,
        canvas: Drawing,
    ) -> Result<Self, libbreenix::error::Error> {
        Ok(Self {
            core: Core::host(name, canvas),
            transport: libcollab::net::TcpTransport::bind(address, port)?,
        })
    }
    pub fn join(address: [u8; 4], port: u16, name: &str) -> Result<Self, libbreenix::error::Error> {
        let mut transport = libcollab::net::TcpTransport::client();
        transport.connect(address, port)?;
        Ok(Self {
            core: Core::join(name),
            transport,
        })
    }
    /// A session of a drawing whose connections somebody else accepts and gives to `adopt`.
    pub fn among(core: Core) -> Self { Self { core, transport: libcollab::net::TcpTransport::client() } }
    /// Go on with somebody's connection, on which `bytes` came so far.
    pub fn adopt(&mut self, fd: libbreenix::types::OwnedFd, bytes: &[u8]) {
        let Ok(id) = self.transport.adopt(fd) else { return };
        self.core.connect(id);
        self.core.receive(id, bytes);
    }
    /// Send what waits, before this side leaves.
    pub fn finish(&mut self) {
        // A test has no kernel of ours to send with.
        for _ in 0..if cfg!(test) { 0 } else { 4 } { self.poll(0); }
    }
    /// What to wait for before the next `poll`: the `window`'s events, news from the others, and
    /// room to send what waits.
    pub fn waits(&self, window: libbreenix::types::Fd) -> Vec<libbreenix::io::PollFd> {
        let ready = |(id, mut fd): (Option<u32>, libbreenix::io::PollFd)| {
            if id.is_some_and(|id| self.core.pending(id)) { fd.events |= libbreenix::io::poll_events::POLLOUT; }
            fd
        };
        let mut waits: Vec<_> = self.transport.poll_fds(&self.core.queues).into_iter().map(ready).collect();
        waits.push(libbreenix::io::PollFd::new(window, libbreenix::io::poll_events::POLLIN));
        waits
    }
    pub fn poll(&mut self, timeout: i32) -> bool {
        use libbreenix::{
            errno::Errno,
            error::Error,
            io::{self, poll_events},
        };
        let before = (
            self.core.model.peer.log().len(),
            self.core
                .model
                .submitted
                .iter()
                .filter(|id| self.core.model.peer.response(**id).is_some())
                .count(),
            self.core.model.peers.clone(),
            self.core.model.state,
            self.core.model.status.clone(),
        );
        let ids: Vec<_> = self
            .transport
            .poll_fds(&self.core.queues)
            .into_iter()
            .filter_map(|(id, _)| id)
            .collect();
        for id in ids {
            if self.core.pending(id) {
                self.core.flush(id, &mut self.transport);
            }
        }
        let entries = self.transport.poll_fds(&self.core.queues);
        let mut fds: Vec<_> = entries.iter().map(|(_, fd)| *fd).collect();
        if io::poll(&mut fds, timeout.clamp(0, 10)).is_ok() {
            for ((id, _), fd) in entries.into_iter().zip(fds) {
                let Some(id) = id else {
                    if fd.revents & poll_events::POLLIN != 0 {
                        // Bound work per dispatch turn even under a connection flood.
                        for _ in 0..16 {
                            match self.transport.accept() {
                                Ok((id, _)) => self.core.connect(id),
                                Err(_) => break,
                            }
                        }
                    }
                    continue;
                };
                if fd.revents & (poll_events::POLLIN | poll_events::POLLHUP | poll_events::POLLERR)
                    != 0
                {
                    let mut bytes = [0u8; 8192];
                    for _ in 0..32 {
                        match self.transport.recv(id, &mut bytes) {
                            Ok(0) => {
                                self.core.closed(id, "disconnected");
                                break;
                            }
                            Ok(n) => self.core.receive(id, &bytes[..n]),
                            Err(Error::Os(Errno::EAGAIN)) => break,
                            Err(_) => {
                                self.core.closed(id, "receive");
                                break;
                            }
                        }
                    }
                }
                self.core.flush(id, &mut self.transport);
            }
        }
        // Drain refusal frames before a protocol-requested close; send errors and
        // queue overflow discard the affected queue and close immediately.
        let closed: Vec<_> = self
            .core
            .closing
            .iter()
            .copied()
            .filter(|id| !self.core.queues.wants_write(*id))
            .collect();
        for id in closed {
            self.transport.close(id);
            self.core.queues.remove(id);
            self.core.closing.remove(&id);
        }
        let after = (
            self.core.model.peer.log().len(),
            self.core
                .model
                .submitted
                .iter()
                .filter(|id| self.core.model.peer.response(**id).is_some())
                .count(),
            self.core.model.peers.clone(),
            self.core.model.state,
            self.core.model.status.clone(),
        );
        before != after
    }
}

#[cfg(test)]
pub(super) fn session_fixture(core: Core) -> Session { Session::among(core) }

impl super::node::Collaboration for Model {
    fn collab_value(&self) -> serde_json::Value {
        use serde_json::json;
        let submitted: Vec<_> = self
            .submitted
            .iter()
            .map(|id| match self.peer.response(*id) {
                Some(Response::Ack { global }) => json!({"id":id,"global":global}),
                Some(Response::Refused(reason)) => {
                    json!({"id":id,"refused":String::from_utf8_lossy(reason)})
                }
                None => json!({"id":id}),
            })
            .collect();
        let applied: Vec<_> = self
            .peer
            .log()
            .iter()
            .filter_map(|m| match m {
                Message::Apply { global, .. } => Some(*global),
                _ => None,
            })
            .collect();
        let peers: Vec<_> = self
            .peers
            .iter()
            .map(|(id, name)| json!({"id":id,"name":name}))
            .collect();
        let pointers: Vec<_> = self
            .pointers
            .iter()
            .map(|(id, p)| json!({"id":id,"at":p.at,"stroke":p.points.len()}))
            .collect();
        json!({"role":self.role,"name":self.name,"peers":peers,"pointers":pointers,"state":self.state,"reason":self.reason,"submitted":submitted,"applied":applied})
    }
}
