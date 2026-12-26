//! Gus Kit's sequenced canvas and bounded session driver.
use super::canvas::{shape::{self, Shape, Style}, textures::Paint, Canvas, Point};
use libcollab::{
    host::{Event, HostCore, Output, VERSION},
    peer::{PeerCore, Response},
    queue::{OutputQueues, Transport},
    sheets::{self, Sheets},
    wire::{self, DrawOp, Message, Presence, MAX_POINTS},
};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    pub canvas: Canvas,
    pub status: String,
    pub id: Option<u8>,
    /// Who began a new drawing, and the one before it, for the app to keep: each one since the app last took
    /// them, for several can come at once.
    pub cleared: Vec<(u8, Canvas)>,
    /// Which drawing the operations so far were for, as the host tells it.
    sheets: Sheets,
    /// `whole`, where it is not `canvas`, until either changes.
    ahead: OnceCell<Option<Canvas>>,
    width: usize,
    height: usize,
}
impl Model {
    fn new(role: &'static str, name: &str, canvas: Canvas, width: usize, height: usize) -> Self {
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
            canvas,
            status: String::new(),
            id: if role == "host" { Some(0) } else { None },
            cleared: Vec::new(),
            sheets: Sheets::default(),
            ahead: OnceCell::new(),
            width,
            height,
        }
    }
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    fn receive(&mut self, msg: Message) -> Result<(), &'static str> {
        match &msg {
            Message::Welcome {
                peer,
                width,
                height,
            } => {
                // A drawing that is there keeps its size.
                if self.state != "connecting" { return Err("protocol"); }
                if *width == 0 || *height == 0 || *width as usize > super::dimensions::MAX_WIDTH || *height as usize > super::dimensions::MAX_HEIGHT {
                    return Err("canvas-size");
                }
                self.id = Some(*peer);
                self.width = *width as usize;
                self.height = *height as usize;
                self.state = "syncing";
            }
            Message::SyncChunk { offset, data } => {
                if *offset as usize + data.len() > self.width * self.height * 4 {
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
                if self.peers.contains_key(peer) && presence.valid(self.width, self.height) {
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
        let apply = match &msg { Message::Apply { peer, op, .. } => Some((*peer, op.clone())), _ => None };
        let end = msg == Message::SyncEnd;
        let replay = end || matches!(msg, Message::Apply { op: DrawOp::Undo, .. });
        self.ahead.take();
        self.peer.receive(msg).map_err(|_| "protocol")?;
        // The drawing that a new one replaces, with what this user did to it that the host will not take any more.
        let mut old = None;
        if let Some((peer, op)) = &apply {
            let clears = *op == DrawOp::Clear && self.state != "syncing";
            let sent = if clears && Some(*peer) != self.id { self.waiting() } else { Vec::new() };
            self.sheets.takes(*peer, op);
            if clears {
                let taken: BTreeSet<u32> = self.waiting().into_iter().map(|(local, _)| local).collect();
                let mut before = self.canvas.clone();
                for (_, op) in sent.iter().filter(|(local, _)| !taken.contains(local)) { draw(&mut before, op); }
                old = Some((*peer, before));
            }
        }
        if self.state == "syncing" {
            // It is drawn once, when all of it is here.
        } else if replay {
            self.replay()?;
            self.complete |= end;
        } else if let Some((_, op)) = apply {
            self.cleared.extend(old);
            draw(&mut self.canvas, &op);
        }
        Ok(())
    }
    fn replay(&mut self) -> Result<(), &'static str> {
        self.canvas = self.drawn(self.peer.log()).ok_or("canvas-size")?;
        Ok(())
    }
    /// The drawing that `log` leaves of the first copy.
    fn drawn(&self, log: &[Message]) -> Option<Canvas> {
        let mut canvas = Canvas::from_bytes(self.width, self.height, self.peer.base_canvas())?;
        for msg in libcollab::live_ops(log) {
            if let Message::Apply { op, .. } = msg {
                draw(&mut canvas, &op);
            }
        }
        Some(canvas)
    }
    /// The drawing with all that this user did, also what has not come back from the host yet: what a
    /// save writes, and what would be lost with the session.
    pub fn whole(&self) -> &Canvas { self.ahead.get_or_init(|| self.with_waiting()).as_ref().unwrap_or(&self.canvas) }
    fn with_waiting(&self) -> Option<Canvas> {
        let waiting = self.waiting();
        if waiting.is_empty() { return None; }
        if waiting.iter().any(|(_, op)| *op == DrawOp::Undo) {
            let mut log = self.peer.log().to_vec();
            for (local, op) in waiting { log.push(Message::Apply { global: log.len() as u64 + 1, peer: self.id?, local, op }); }
            return self.drawn(&log);
        }
        let mut canvas = self.canvas.clone();
        for (_, op) in waiting { draw(&mut canvas, &op); }
        Some(canvas)
    }
    /// What this user did that the host has not answered yet, without what it will refuse: the rest of what
    /// was for a drawing that somebody replaced.
    fn waiting(&self) -> Vec<(u32, DrawOp)> {
        let (me, mut sheets) = (self.id.unwrap_or(0), self.sheets.clone());
        self.peer.waiting().into_iter().filter(|(_, op)| sheets.takes(me, op)).map(|(local, op)| (local, op.clone())).collect()
    }
    /// Whether this user began a new drawing that the host has not cleared for yet.
    pub fn begins(&self) -> bool { self.peer.waiting().iter().any(|(_, op)| **op == DrawOp::Clear) }
    pub fn undo_depth(&self) -> usize {
        libcollab::live_ops(self.peer.log())
            .iter()
            .filter(|msg| matches!(msg,Message::Apply {peer,..} if Some(*peer)==self.id))
            .filter_map(libcollab::gesture_key)
            .collect::<BTreeSet<_>>()
            .len()
    }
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

pub fn draw(c: &mut Canvas, op: &DrawOp) {
    let p = |x: i16, y: i16| (i32::from(x), i32::from(y));
    match *op {
        DrawOp::StrokeSegment { tool, x0, y0, x1, y1, width, color, .. } => {
            let points = [p(x0, y0), p(x1, y1)];
            if tool == 6 { c.erase(&points, width.into()); } else { c.brush(&points, width.into(), color); }
        }
        DrawOp::Pencil {
            x0,
            y0,
            x1,
            y1,
            color,
        } => c.pencil(&[p(x0, y0), p(x1, y1)], color),
        DrawOp::Brush {
            x0,
            y0,
            x1,
            y1,
            width,
            color,
        } => c.brush(&[p(x0, y0), p(x1, y1)], width.into(), color),
        DrawOp::Eraser {
            x0,
            y0,
            x1,
            y1,
            width,
        } => c.erase(&[p(x0, y0), p(x1, y1)], width.into()),
        DrawOp::Line {
            x0,
            y0,
            x1,
            y1,
            color,
        } => c.line(p(x0, y0), p(x1, y1), color),
        DrawOp::Rectangle {
            x,
            y,
            width,
            height,
            color,
        } => c.rectangle(
            p(x, y),
            (
                i32::from(x) + i32::from(width),
                i32::from(y) + i32::from(height),
            ),
            color,
        ),
        DrawOp::Circle {
            x,
            y,
            radius,
            color,
        } => c.circle(
            p(x, y),
            (i32::from(x) + i32::from(radius), i32::from(y)),
            color,
        ),
        DrawOp::Fill { x, y, color } => c.fill(p(x, y), color),
        DrawOp::Textured { tool: 5, texture, color, x0, y0, .. } => c.fill_with(p(x0, y0), Paint { texture, color }),
        DrawOp::Textured { width, texture, color, x0, y0, x1, y1, .. } =>
            c.stroke(&[p(x0, y0), p(x1, y1)], width.into(), Paint { texture, color }),
        DrawOp::Shape { tool, width, style, texture, color, ref points } => {
            let points: Vec<Point> = points.iter().map(|&(x, y)| p(x, y)).collect();
            c.shape(&Shape::new(tool.into(), Style::of(style), width.into(), &points), Paint { texture, color });
        }
        DrawOp::Letters { texture, color, x, y, width, ref coverage, .. } =>
            c.letters(p(x, y), usize::from(width), libcollab::coverage::runs(coverage), Paint { texture, color }),
        DrawOp::Clear => c.clear(),
        DrawOp::Undo => {}
    }
}
/// A stroke in progress as it travels: a shape is its two ends or its corners, and one with more points than a
/// message carries leaves some out.
pub fn in_progress(tool: usize, points: &[Point]) -> Vec<(i16, i16)> {
    let Some((&last, path)) = points.split_last() else { return Vec::new() };
    let step = if (2..=5).contains(&tool) { path.len().max(1) } else { points.len().div_ceil(MAX_POINTS - 1) };
    path.iter().step_by(step).chain([&last]).map(|&(x, y)| (x as i16, y as i16)).collect()
}
/// Convert a completed gesture to wire operations: one for a shape, and one for each segment of a
/// polyline.
pub fn stroke(tool: usize, width: i32, style: Style, paint: Paint, points: &[Point]) -> Vec<DrawOp> {
    let Some(&(x, y)) = points.first() else {
        return Vec::new();
    };
    let &(last_x, last_y) = points.last().unwrap();
    let color = paint.color;
    let (x0, y0, x1, y1) = (x as i16, y as i16, last_x as i16, last_y as i16);
    let width = width as u8;
    let is_shape = matches!(tool, shape::LINE | shape::RECTANGLE | shape::CIRCLE | shape::POLYGON);
    if is_shape && (tool == shape::POLYGON || width > 1 || style != Style::Outline || !paint.is_plain()) {
        let points = if tool == shape::POLYGON { points.to_vec() } else { vec![(x, y), (last_x, last_y)] };
        return vec![DrawOp::Shape {
            tool: tool as u8, width, style: style as u8, texture: paint.texture, color,
            points: points.into_iter().map(|(x, y)| (x as i16, y as i16)).collect(),
        }];
    }
    let segments = || -> Vec<(Point, Point)> {
        if points.len() == 1 { vec![(points[0], points[0])] } else { points.windows(2).map(|p| (p[0], p[1])).collect() }
    };
    if !paint.is_plain() && tool != 6 {
        // A fill is at its press.
        let parts = if tool < 2 { segments() } else { vec![((x, y), (x, y))] };
        // The session gives each its gesture as it leaves.
        return parts.into_iter().map(|(a, b)| DrawOp::Textured {
            gesture: 0, tool: tool as u8, width, texture: paint.texture, color,
            x0: a.0 as i16, y0: a.1 as i16, x1: b.0 as i16, y1: b.1 as i16,
        }).collect();
    }
    match tool {
        2 => vec![DrawOp::Line {
            x0,
            y0,
            x1,
            y1,
            color,
        }],
        3 => vec![DrawOp::Rectangle {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
            color,
        }],
        4 => {
            let n = (last_x - x).pow(2) + (last_y - y).pow(2);
            let mut r = 0;
            while (r + 1) * (r + 1) <= n {
                r += 1;
            }
            vec![DrawOp::Circle {
                x: x0,
                y: y0,
                radius: r as i16,
                color,
            }]
        }
        5 => vec![DrawOp::Fill {
            x: x0,
            y: y0,
            color,
        }],
        _ => {
            segments()
                .into_iter()
                .map(|(a, b)| {
                    let (x0, y0, x1, y1) = (a.0 as i16, a.1 as i16, b.0 as i16, b.1 as i16);
                    match tool {
                        0 if width == 1 => DrawOp::Pencil {
                            x0,
                            y0,
                            x1,
                            y1,
                            color,
                        },
                        0 | 1 => DrawOp::Brush {
                            x0,
                            y0,
                            x1,
                            y1,
                            width,
                            color,
                        },
                        _ => DrawOp::Eraser {
                            x0,
                            y0,
                            x1,
                            y1,
                            width,
                        },
                    }
                })
                .collect()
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
    pub fn host(name: &str, canvas: Canvas, width: usize, height: usize) -> Self {
        let host = HostCore::session(
            width as u16,
            height as u16,
            canvas.to_bytes(),
            name.as_bytes().to_vec(),
        );
        let mut core = Self {
            model: Model::new("host", name, canvas, width, height),
            queues: OutputQueues::new(),
            host: Some(host),
            input: Vec::new(),
            arrived: 0,
            closing: BTreeSet::new(),
        };
        let base = core.host.as_ref().unwrap().base_canvas().to_vec();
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
            model: Model::new("peer", name, Canvas::new(800, 424), 800, 424),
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
        for op in ops {
            let segment = match op {
                DrawOp::Pencil { x0,y0,x1,y1,color } =>
                    DrawOp::StrokeSegment { gesture,tool:0,x0,y0,x1,y1,width:1,color },
                DrawOp::Brush { x0,y0,x1,y1,width,color } =>
                    DrawOp::StrokeSegment { gesture,tool:1,x0,y0,x1,y1,width,color },
                DrawOp::Eraser { x0,y0,x1,y1,width } =>
                    DrawOp::StrokeSegment { gesture,tool:6,x0,y0,x1,y1,width,color:[255;3] },
                DrawOp::Textured { tool,width,texture,color,x0,y0,x1,y1,.. } =>
                    DrawOp::Textured { gesture,tool,width,texture,color,x0,y0,x1,y1 },
                DrawOp::Letters { texture,color,x,y,width,height,coverage,.. } =>
                    DrawOp::Letters { gesture,texture,color,x,y,width,height,coverage },
                other => other,
            };
            self.submit(segment);
        }
    }
    /// Begin a new drawing with a picture on it, or with none. Whoever begins one at the same moment, everybody
    /// gets one of the two whole.
    pub fn begin(&mut self, picture: Vec<DrawOp>) {
        self.submit(DrawOp::Clear);
        // A host clears at once, and its app has kept what it cleared.
        if self.host.is_some() { self.model.cleared.pop(); }
        if picture.is_empty() { return; }
        self.submit_stroke([sheets::opening(0)].into_iter().chain(picture).collect());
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
    /// How much of the host's picture is here, in percent, once its size is known. What moves in it and what
    /// was drawn in the session come after its pixels, so it is 100 only once the last message says that
    /// all is here.
    pub fn share(&self) -> Option<usize> {
        let (model, whole) = (&self.model, self.model.width * self.model.height * 3);
        match model.state {
            "connecting" => None,
            "syncing" => Some(((model.peer.base_canvas().len() + self.input.len()) * 100 / whole).min(99)),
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
                    let base = self.host.as_ref().unwrap().base_canvas().to_vec();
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
        canvas: Canvas,
        width: usize,
        height: usize,
    ) -> Result<Self, libbreenix::error::Error> {
        Ok(Self {
            core: Core::host(name, canvas, width, height),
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
                                Ok(id) => self.core.connect(id),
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
pub(super) fn session_fixture(core: Core) -> Session {
    Session { core, transport: libcollab::net::TcpTransport::client() }
}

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
