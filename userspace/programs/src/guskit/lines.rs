//! The lines to the other members (`libcollab::line`): one connection to each, on which both sides say what is open and
//! what is looked at, and which carries the session of every drawing of the one that the other has open.
//!
//! Whichever side reaches the other first has the line. When both did at the same moment, the one that the smaller key
//! began stays, and the other one goes once nobody visits over it.
use super::{collab::{Core, OVER_LINES}, members::Found, tabs::Visit as Visiting, App};
use libbreenix::{io::{poll_events, PollFd}, types::Fd};
use libcollab::{host::VERSION, line::{Heard, Line, Visit}, queue::Transport, wire::{self, Looks, Message, Open}};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// How often a side says what is open also when nothing changed, and after how long without a word a line is lost.
const EVERY: Duration = Duration::from_secs(2);
const SILENCE: Duration = Duration::from_secs(12);
/// What a line takes in at most in a turn of the window's loop, before the others have theirs.
const TURN: usize = 512 << 10;

struct Link {
    socket: TcpStream,
    line: Line,
    /// The member's place in the file.
    member: usize,
    /// Whether this side began it, and the key of the other one.
    dialed: bool,
    key: u64,
    looks: Looks,
    drawings: Vec<Open>,
    /// When something came last, and what this side said last, and when.
    heard: Instant,
    told: Option<(Looks, Vec<Open>, Instant)>,
    /// The number of the last visit from here.
    visits: u32,
    /// Those who visit over this line: the drawing here, and the connection's number in its session.
    guests: BTreeMap<u32, (u32, u32)>,
    lost: bool,
}
impl Link {
    fn read(&mut self, now: Instant) {
        let mut part = [0; 16 << 10];
        let mut room = TURN;
        while room > 0 {
            match self.socket.read(&mut part) {
                Ok(0) => { self.lost = true; return; }
                Ok(n) => { self.line.take(&part[..n]); self.heard = now; room = room.saturating_sub(n); }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => { self.lost = true; return; }
            }
        }
    }
    /// Send what waits; returns whether all of it went, and there was some.
    fn write(&mut self) -> bool {
        let mut any = false;
        while !self.line.unsent().is_empty() {
            match self.socket.write(self.line.unsent()) {
                Ok(0) => { self.lost = true; return false; }
                Ok(n) => { self.line.sent(n); any = true; }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return false,
                Err(_) => { self.lost = true; return false; }
            }
        }
        any
    }
}

/// A visit that waits, because the drawing is not ready for a session, with what came for it: the line, and the frame.
type Waiting = (u32, Visit, Vec<u8>);

#[derive(Default)]
pub struct Lines {
    /// The number that this running Gus Kit chose for itself.
    key: u64,
    links: BTreeMap<u32, Link>,
    last: u32,
    /// The connections of all visitors so far.
    guests: u32,
    waiting: Vec<Waiting>,
}
impl Lines {
    pub fn new(key: u64) -> Self { Self { key, ..Self::default() } }
    pub fn key(&self) -> u64 { self.key }
    /// Have a line that a member's Gus Kit took or began. `rest` is what came on it so far.
    pub fn add(&mut self, socket: TcpStream, member: usize, dialed: bool, key: u64, rest: &[u8], now: Instant) {
        if socket.set_nonblocking(true).is_err() { return; }
        // A stroke in progress goes out as it is, and not once more of it is there.
        let _ = socket.set_nodelay(true);
        let mut line = Line::default();
        line.take(rest);
        self.last += 1;
        self.links.insert(self.last, Link { socket, line, member, dialed, key, looks: Looks::Nowhere, drawings: Vec::new(), heard: now, told: None, visits: 0, guests: BTreeMap::new(), lost: false });
    }
    pub fn found(&mut self, member: usize, found: Found, now: Instant) { self.add(found.socket, member, true, found.key, &found.rest, now); }
    /// The members to whom there is a line.
    pub fn has(&self, member: usize) -> bool { self.links.values().any(|link| link.member == member) }
    /// What a member has open and looks at. Of two Gus Kits there, the one with the drawings counts.
    pub fn told(&self, member: usize) -> Option<(&Looks, &[Open])> {
        let of = || self.links.values().filter(|link| link.member == member);
        of().find(|link| !link.drawings.is_empty()).or_else(|| of().next()).map(|link| (&link.looks, &link.drawings[..]))
    }
    /// Begin a visit of a member's drawing: over which line, and its number there.
    pub fn visit(&mut self, member: usize, drawing: u32) -> Option<(u32, u32)> {
        let key = self.key;
        let (&id, link) = self.links.iter_mut().filter(|(_, link)| link.member == member && !link.lost && link.drawings.iter().any(|open| open.id == drawing)).max_by_key(|(_, link)| link.stays(key))?;
        link.visits += 1;
        Some((id, link.visits))
    }
    pub fn waits(&self) -> impl Iterator<Item = PollFd> + '_ {
        self.links.values().map(|link| PollFd::new(Fd::from_raw(link.socket.as_raw_fd() as u64), poll_events::POLLIN | if link.line.unsent().is_empty() { 0 } else { poll_events::POLLOUT }))
    }
    /// The last words of a drawing here that closes, to everybody who has it open.
    fn close(&mut self, page: u32, core: &mut Core) {
        for link in self.links.values_mut() {
            link.guests.retain(|&visit, &mut (of, conn)| {
                if of != page { return true; }
                let mut to = link.line.channel(Visit { mine: true, visit, drawing: page }, true);
                core.flush(conn, &mut to);
                let _ = to.send(conn, &wire::encode(&Message::Bye).unwrap_or_default());
                false
            });
        }
    }
    /// The same of a visit.
    fn part(&mut self, visit: &Visiting, core: &mut Core) {
        let Some(link) = self.links.get_mut(&visit.link) else { return };
        let mut to = link.line.channel(visit.on_line(), true);
        core.flush(1, &mut to);
        // A session that ended here alone, as with a full queue, has said nothing.
        if core.model.state == "disconnected" { let _ = to.send(1, &wire::encode(&Message::Bye).unwrap_or_default()); }
    }
    /// Send all that waits, for a moment at most, before the program ends.
    pub fn finish(&mut self) {
        let until = Instant::now() + Duration::from_millis(200);
        for link in self.links.values_mut() {
            while !link.line.unsent().is_empty() && !link.lost && Instant::now() < until {
                if !link.write() { std::thread::sleep(Duration::from_millis(1)); }
            }
        }
    }
}
impl Link {
    /// Whether this is the line that stays when both sides began one.
    fn stays(&self, key: u64) -> bool { self.dialed == (key < self.key) }
}

impl App {
    /// The lines' turn in the window's loop: hear what the others say, give each session what came for it, say what is
    /// open here, and send what the sessions have to send.
    pub fn converse(&mut self, now: Instant) {
        let Some(group) = &mut self.group else { return };
        let mut lines = std::mem::take(&mut group.lines);
        let held: Vec<Waiting> = std::mem::take(&mut lines.waiting);
        for (link, visit, bytes) in held { self.hear_frame(&mut lines, link, visit, bytes); }
        for id in lines.links.keys().copied().collect::<Vec<_>>() { self.listen_to(&mut lines, id, now); }
        self.drop_lines(&mut lines, now);
        self.say_what_is_open(&mut lines, now);
        self.send_sessions(&mut lines);
        if let Some(group) = &mut self.group { group.lines = lines; }
    }
    fn listen_to(&mut self, lines: &mut Lines, id: u32, now: Instant) {
        let Some(link) = lines.links.get_mut(&id) else { return };
        link.read(now);
        loop {
            let Some(link) = lines.links.get_mut(&id) else { return };
            match link.line.heard() {
                Ok(None) => return,
                Ok(Some(Heard::Answer { version: VERSION, looks, drawings, .. })) => (link.looks, link.drawings) = (looks, drawings),
                Ok(Some(Heard::Ask { version: VERSION, key, .. })) => (link.key, link.told) = (key, None),
                Ok(Some(Heard::Frame(visit, bytes))) => self.hear_frame(lines, id, visit, bytes),
                Ok(Some(_)) | Err(_) => { link.lost = true; return; }
            }
        }
    }
    /// A frame of a visit goes to its session. The first of one from there begins it.
    fn hear_frame(&mut self, lines: &mut Lines, id: u32, visit: Visit, bytes: Vec<u8>) {
        let Some(link) = lines.links.get_mut(&id) else { return };
        if !visit.mine {
            if let Some(session) = self.visit_on(id, visit.visit) { session.core.receive(1, &bytes); }
            return;
        }
        let (page, conn) = match link.guests.get(&visit.visit) {
            Some(guest) => *guest,
            None => {
                // What still comes from somebody whose visit is over is for nobody.
                let waits = lines.waiting.iter().any(|(of, v, _)| *of == id && v.visit == visit.visit);
                // Nor does anybody wait who gave up meanwhile.
                if waits && matches!(wire::decode(&bytes), Ok(Some((Message::Bye, _)))) { lines.waiting.retain(|(of, v, _)| *of != id || v.visit != visit.visit); return; }
                if !waits && !matches!(wire::decode(&bytes), Ok(Some((Message::Hello { .. }, _)))) { return; }
                match self.lets_in(visit.drawing) {
                    Some(true) if !waits => {}
                    Some(_) => { lines.waiting.push((id, visit, bytes)); return; }
                    None => { let _ = link.line.channel(visit, true).send(0, &wire::encode(&Message::Bye).unwrap_or_default()); return; }
                }
                self.share_page(visit.drawing);
                lines.guests += 1;
                let guest = (visit.drawing, OVER_LINES + lines.guests);
                link.guests.insert(visit.visit, guest);
                if let Some(session) = self.session_of(guest.0) { session.core.connect(guest.1); }
                guest
            }
        };
        if let Some(session) = self.session_of(page) { session.core.receive(conn, &bytes); }
    }
    /// Let go of the lines that are lost, and of the second one to the same Gus Kit. Whoever visited over a lost one is
    /// gone, and what this user visited there stays as a copy.
    fn drop_lines(&mut self, lines: &mut Lines, now: Instant) {
        for link in lines.links.values_mut() { link.lost |= now.duration_since(link.heard) >= SILENCE; }
        let spare = |id: u32, link: &Link| {
            let better = |(&other, of): (&u32, &Link)| other != id && !of.lost && of.key == link.key && of.member == link.member && (of.stays(lines.key), other) > (link.stays(lines.key), id);
            link.key != 0 && link.guests.is_empty() && lines.links.iter().any(better) && !self.visits_over(id)
        };
        let gone: Vec<u32> = lines.links.iter().filter(|(&id, link)| link.lost || spare(id, link)).map(|(&id, _)| id).collect();
        for id in gone {
            let Some(link) = lines.links.remove(&id) else { continue };
            for (page, conn) in link.guests.into_values() { if let Some(session) = self.session_of(page) { session.core.closed(conn, "disconnected"); } }
            self.lose_visits(id);
        }
        lines.waiting.retain(|(id, ..)| lines.links.contains_key(id));
        let Some(group) = &self.group else { return };
        for member in 0..group.members.len() { group.asker.hold(member, lines.has(member)); }
    }
    fn say_what_is_open(&self, lines: &mut Lines, now: Instant) {
        if lines.links.is_empty() { return; }
        let drawings = self.open_here();
        for link in lines.links.values_mut() {
            let looks = self.looks_for(link.member);
            if link.told.as_ref().is_some_and(|(was, had, at)| *was == looks && *had == drawings && now.duration_since(*at) < EVERY) { continue; }
            link.line.say(&Message::Answer { version: VERSION, key: lines.key, looks: looks.clone(), drawings: drawings.clone() });
            link.told = Some((looks, drawings.clone(), now));
        }
    }
    fn send_sessions(&mut self, lines: &mut Lines) {
        for (&id, link) in &mut lines.links {
            // As much as the network takes, but for the rest of a large drawing, which takes turns with the window.
            for _ in 0..4 {
                let (line, guests) = (&mut link.line, &mut link.guests);
                guests.retain(|&visit, &mut (page, conn)| {
                    let Some(session) = self.session_of(page) else { return false };
                    if session.core.pending(conn) { session.core.flush(conn, &mut line.channel(Visit { mine: true, visit, drawing: page }, false)); }
                    !session.core.is_over(conn)
                });
                self.each_visit(id, |visit, core| if core.pending(1) { core.flush(1, &mut line.channel(visit.on_line(), false)); });
                if !link.write() { break; }
            }
        }
    }
    /// The last words of a drawing's session, for whoever has it open or whoever's it is.
    pub fn say_goodbye(&mut self, page: u32, visit: Option<&Visiting>, core: &mut Core) {
        let Some(group) = &mut self.group else { return };
        match visit { Some(visit) => group.lines.part(visit, core), None => group.lines.close(page, core) }
    }
}
