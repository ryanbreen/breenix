//! The session's port while a file names the user group (`members`). Whoever comes from a member's address may ask what is
//! open here, and that connection becomes a line (`lines`), or join the drawing, and it goes to the drawing's session. One with
//! another version of the protocol learns this one's number, and begins neither. A connection from any other address is
//! closed without a word.
use libbreenix::{io::{self, poll_events, PollFd}, types::OwnedFd};
use libcollab::{host::{version_refusal, VERSION}, net::TcpTransport, queue::{OutputQueues, SendError, Transport}, wire::{self, Looks, Message}};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a connection stays that says nothing, how many there may be, and how long the longest question can be.
const IDLE: Duration = Duration::from_secs(10);
const MOST: usize = 32;
const LONGEST: usize = 256;
/// How often a port that another program has is tried again.
const AGAIN: Duration = Duration::from_secs(3);

/// What somebody at the door wants.
#[derive(Debug, PartialEq, Eq)]
enum Wish {
    /// It is not said yet.
    Unknown,
    /// To join the drawing that Host Session opened, or the one in front.
    Joins,
    /// A line, as a member of that name with a Gus Kit of that number.
    Line(u64, Vec<u8>),
    /// Nothing more: the connection ends once `out` has gone out.
    Refused,
}
/// Somebody at the door.
struct Caller {
    since: Instant,
    address: [u8; 4],
    /// Whether the file names the computer; else it may join, once somebody hosted for all.
    named: bool,
    bytes: Vec<u8>,
    /// The answer, as far as it has not gone out.
    out: Vec<u8>,
    wish: Wish,
}
impl Caller {
    fn new(since: Instant, address: [u8; 4], named: bool) -> Self { Self { since, address, named, bytes: Vec::new(), out: Vec::new(), wish: Wish::Unknown } }
    /// Whether it goes on elsewhere, with what came so far.
    fn goes(&self) -> bool { matches!(self.wish, Wish::Joins | Wish::Line(..)) }
    /// Take in what came. Returns false if it is not a question or a join, which ends the connection.
    fn take(&mut self, now: Instant, bytes: &[u8]) -> bool {
        if self.wish == Wish::Refused { return true; }
        self.bytes.extend_from_slice(bytes);
        while !self.goes() {
            match wire::decode(&self.bytes) {
                Ok(Some((Message::Ask { version: VERSION, key, name }, _))) if self.named => self.wish = Wish::Line(key, name),
                // It can ask again, and what it hears each time is this number.
                Ok(Some((Message::Ask { .. }, used))) if self.named && self.out.is_empty() => {
                    self.bytes.drain(..used);
                    self.since = now;
                    self.out = wire::encode(&Message::Answer { version: VERSION, key: 0, looks: Looks::Nowhere, drawings: Vec::new() }).unwrap_or_default();
                }
                // The session reads this one again.
                Ok(Some((Message::Hello { version, .. }, _))) => match version_refusal(version) {
                    None => self.wish = Wish::Joins,
                    Some(reason) => {
                        (self.wish, self.since) = (Wish::Refused, now);
                        self.out.extend(wire::encode(&Message::JoinRefused { reason: reason.to_vec() }).unwrap_or_default());
                        return true;
                    }
                },
                Ok(None) => return self.bytes.len() <= LONGEST,
                _ => return false,
            }
        }
        // What comes behind it waits in the socket.
        self.bytes.len() <= LONGEST + 1024
    }
}

pub struct Door {
    port: u16,
    transport: Option<TcpTransport>,
    tried: Option<Instant>,
    callers: BTreeMap<u32, Caller>,
    /// Whether anybody may join, as after Host Session.
    pub open: bool,
}
/// A connection that goes on elsewhere, and all that came on it so far.
pub struct Visitor { pub fd: OwnedFd, pub bytes: Vec<u8>, pub line: Option<Asks> }
/// Who asks for a line: from where, by what name, and the number of the Gus Kit there.
pub struct Asks { pub address: [u8; 4], pub name: Vec<u8>, pub key: u64 }

impl Door {
    pub fn new(port: u16) -> Self { Self { port, transport: None, tried: None, callers: BTreeMap::new(), open: false } }
    /// Whether this Gus Kit has the port: another one here can have it.
    pub fn listens(&self) -> bool { self.transport.is_some() }
    pub fn port(&self) -> u16 { self.port }
    /// Have the port, if it is free.
    pub fn listen(&mut self, now: Instant) {
        if self.transport.is_some() || self.tried.is_some_and(|at| now.duration_since(at) < AGAIN) { return; }
        self.tried = Some(now);
        self.transport = TcpTransport::bind([0; 4], self.port).ok();
    }
    /// What to wait for beside the window's events.
    pub fn waits(&self) -> impl Iterator<Item = PollFd> + '_ {
        let fds = self.transport.iter().flat_map(|transport| transport.poll_fds(&OutputQueues::new()));
        fds.filter(|(id, _)| id.is_none_or(|id| self.callers.get(&id).is_some_and(|caller| !caller.goes()))).map(|(_, fd)| fd)
    }
    /// Take in who comes. Returns those who ask for a line, and those who join, once the drawing is `ready` for them; until
    /// then they wait.
    pub fn turn(&mut self, now: Instant, ready: bool, knows: impl Fn([u8; 4]) -> bool) -> Vec<Visitor> {
        let Some(transport) = &mut self.transport else { return Vec::new() };
        let entries = transport.poll_fds(&OutputQueues::new());
        let mut fds: Vec<_> = entries.iter().map(|(_, fd)| *fd).collect();
        if !io::poll(&mut fds, 0).is_ok_and(|n| n > 0) && self.callers.is_empty() { return Vec::new(); }
        let mut gone = Vec::new();
        let ready_to_read = |fd: &PollFd| fd.revents & (poll_events::POLLIN | poll_events::POLLHUP | poll_events::POLLERR) != 0;
        for ((id, _), _) in entries.into_iter().zip(fds).filter(|(_, fd)| ready_to_read(fd)) {
            let Some(id) = id else {
                // Bounded, also under a flood of connections.
                for _ in 0..16 {
                    let Ok((id, address)) = transport.accept() else { break };
                    let named = knows(address);
                    if self.callers.len() < MOST && (named || self.open) { self.callers.insert(id, Caller::new(now, address, named)); } else { transport.close(id); }
                }
                continue;
            };
            let Some(caller) = self.callers.get_mut(&id).filter(|caller| !caller.goes()) else { continue };
            let mut bytes = [0; LONGEST];
            let kept = match transport.recv(id, &mut bytes) {
                Ok(n) if n > 0 => caller.take(now, &bytes[..n]),
                Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::EAGAIN)) => true,
                _ => false,
            };
            if !kept { gone.push(id); }
        }
        for (&id, caller) in &mut self.callers {
            if !caller.out.is_empty() {
                match transport.send(id, &caller.out) {
                    Ok(n) => { caller.out.drain(..n); }
                    Err(SendError::WouldBlock) => {}
                    Err(SendError::Other(_)) => gone.push(id),
                }
            }
            let told = caller.wish == Wish::Refused && caller.out.is_empty();
            if told || !caller.goes() && now.duration_since(caller.since) >= IDLE { gone.push(id); }
        }
        for id in gone { self.callers.remove(&id); transport.close(id); }
        let going: Vec<u32> = self.callers.iter().filter(|(_, caller)| caller.goes() && (ready || caller.wish != Wish::Joins)).map(|(&id, _)| id).collect();
        going.into_iter().filter_map(|id| {
            let (fd, caller) = (transport.take(id)?, self.callers.remove(&id)?);
            let line = if let Wish::Line(key, name) = caller.wish { Some(Asks { address: caller.address, name, key }) } else { None };
            Some(Visitor { fd, bytes: caller.bytes, line })
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_gets_a_line_or_joins_and_a_stranger_s_bytes_end_it() {
        let now = Instant::now();
        let new = |named| Caller::new(now, [192, 0, 2, 1], named);
        let ask = |version| wire::encode(&Message::Ask { version, key: 5, name: b"Sam".to_vec() }).unwrap();
        let (ours, theirs, hello) = (ask(VERSION), ask(VERSION - 1), wire::encode(&Message::Hello { version: VERSION, name: b"Sam".to_vec() }).unwrap());
        let mut caller = new(true);
        // The question comes byte by byte, and goes on to the line as it came, with what is behind it.
        for byte in &ours[..5] { assert!(caller.take(now, &[*byte]) && !caller.goes()); }
        assert!(caller.take(now, &[&ours[5..], b"more"].concat()) && caller.wish == Wish::Line(5, b"Sam".to_vec()));
        assert_eq!((caller.bytes, caller.out.len()), ([&ours[..], b"more"].concat(), 0));
        // One of another version hears this one's number, each time that it asks.
        let mut caller = new(true);
        for _ in 0..2 {
            assert!(caller.take(now, &theirs) && !caller.goes());
            let answer = std::mem::take(&mut caller.out);
            assert!(matches!(wire::decode(&answer), Ok(Some((Message::Answer { version: VERSION, .. }, _)))));
        }
        // A join goes on to the session as it came.
        assert!(caller.take(now, &hello) && caller.wish == Wish::Joins && caller.bytes == hello);
        // One with another version is told why, and is no join, so that no session begins for it.
        for (version, why) in [(VERSION - 1, "this session needs the newer Gus Kit"), (VERSION + 1, "the host needs the newer Gus Kit")] {
            let mut caller = new(true);
            let hello = wire::encode(&Message::Hello { version, name: b"Sam".to_vec() }).unwrap();
            assert!(caller.take(now, &hello) && caller.take(now, b"more") && caller.wish == Wish::Refused);
            assert_eq!(wire::decode(&caller.out), Ok(Some((Message::JoinRefused { reason: why.into() }, caller.out.len()))));
        }
        // Two questions without room for an answer, what is no question, and one that never ends.
        let twice = [&theirs[..], &theirs].concat();
        let long = [&[0xbc, 1, 255, 255][..], &[7; LONGEST]].concat();
        for wrong in [&twice[..], b"GET / HTTP/1.1\r\n", &wire::encode(&Message::Bye).unwrap(), &long] { assert!(!new(true).take(now, wrong)); }
        // Whoever the file does not name may at most join.
        assert!(!new(false).take(now, &ours) && !new(false).take(now, &theirs));
        assert!(new(false).take(now, &hello));
    }
}
