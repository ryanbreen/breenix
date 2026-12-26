//! The session's port while a file names the user group (`members`). Whoever comes from a member's address may ask what is
//! open here, which joins nothing, or join the drawing: that connection goes to the drawing's session. A join with another
//! version of the protocol is refused here, so that it begins no session. A connection from any other address is closed
//! without a word.
use libbreenix::{io::{self, poll_events, PollFd}, types::OwnedFd};
use libcollab::{host::{version_refusal, VERSION}, net::TcpTransport, queue::{OutputQueues, SendError, Transport}, wire::{self, Message, Open}};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a connection stays that says nothing, how many there may be, and how long the longest question is.
const IDLE: Duration = Duration::from_secs(10);
const MOST: usize = 32;
const LONGEST: usize = 256;
/// How often a port that another program has is tried again.
const AGAIN: Duration = Duration::from_secs(3);

/// Somebody at the door.
struct Caller {
    since: Instant,
    /// Whether the file names the computer; else it may join, once somebody hosted for all.
    named: bool,
    bytes: Vec<u8>,
    /// The answer, as far as it has not gone out.
    out: Vec<u8>,
    joins: bool,
    /// Whether the connection ends once `out` has gone out.
    refused: bool,
}
impl Caller {
    fn new(since: Instant, named: bool) -> Self { Self { since, named, bytes: Vec::new(), out: Vec::new(), joins: false, refused: false } }
    /// Take in what came. Returns false if it is not a question or a join, which ends the connection.
    fn take(&mut self, now: Instant, bytes: &[u8], open: &[Open]) -> bool {
        if self.refused { return true; }
        self.bytes.extend_from_slice(bytes);
        while !self.joins {
            match wire::decode(&self.bytes) {
                Ok(Some((Message::Ask { .. }, used))) if self.named && self.out.is_empty() => {
                    self.bytes.drain(..used);
                    self.since = now;
                    self.out = wire::encode(&Message::Answer { version: VERSION, drawings: open.to_vec() }).unwrap_or_default();
                }
                // The session reads this one again.
                Ok(Some((Message::Hello { version, .. }, _))) => match version_refusal(version) {
                    None => self.joins = true,
                    Some(reason) => {
                        (self.refused, self.since) = (true, now);
                        self.out.extend(wire::encode(&Message::JoinRefused { reason: reason.to_vec() }).unwrap_or_default());
                        return true;
                    }
                },
                Ok(None) => return self.bytes.len() <= LONGEST,
                _ => return false,
            }
        }
        // What comes behind a join waits in the socket.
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
/// A connection that joins, and what came on it so far.
pub type Visitor = (OwnedFd, Vec<u8>);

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
        fds.filter(|(id, _)| id.is_none_or(|id| self.callers.get(&id).is_some_and(|caller| !caller.joins))).map(|(_, fd)| fd)
    }
    /// Answer who asks, with the drawings that are `open` here. Returns those who join, once the drawing is `ready` for
    /// them; until then they wait.
    pub fn turn(&mut self, now: Instant, ready: bool, knows: impl Fn([u8; 4]) -> bool, open: impl FnOnce() -> Vec<Open>) -> Vec<Visitor> {
        let Some(transport) = &mut self.transport else { return Vec::new() };
        let entries = transport.poll_fds(&OutputQueues::new());
        let mut fds: Vec<_> = entries.iter().map(|(_, fd)| *fd).collect();
        if !io::poll(&mut fds, 0).is_ok_and(|n| n > 0) && self.callers.is_empty() { return Vec::new(); }
        let (mut gone, mut open, mut news) = (Vec::new(), Some(open), None);
        let ready_to_read = |fd: &PollFd| fd.revents & (poll_events::POLLIN | poll_events::POLLHUP | poll_events::POLLERR) != 0;
        for ((id, _), _) in entries.into_iter().zip(fds).filter(|(_, fd)| ready_to_read(fd)) {
            let Some(id) = id else {
                // Bounded, also under a flood of connections.
                for _ in 0..16 {
                    let Ok((id, address)) = transport.accept() else { break };
                    let named = knows(address);
                    if self.callers.len() < MOST && (named || self.open) { self.callers.insert(id, Caller::new(now, named)); } else { transport.close(id); }
                }
                continue;
            };
            let Some(caller) = self.callers.get_mut(&id).filter(|caller| !caller.joins) else { continue };
            let mut bytes = [0; LONGEST];
            let kept = match transport.recv(id, &mut bytes) {
                Ok(n) if n > 0 => caller.take(now, &bytes[..n], news.get_or_insert_with(|| open.take().map_or_else(Vec::new, |open| open()))),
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
            let told = caller.refused && caller.out.is_empty();
            if told || !caller.joins && now.duration_since(caller.since) >= IDLE { gone.push(id); }
        }
        for id in gone { self.callers.remove(&id); transport.close(id); }
        let joining: Vec<u32> = self.callers.iter().filter(|(_, caller)| ready && caller.joins).map(|(&id, _)| id).collect();
        joining.into_iter().filter_map(|id| Some((transport.take(id)?, self.callers.remove(&id)?.bytes))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_gets_an_answer_or_joins_and_a_stranger_s_bytes_end_it() {
        let now = Instant::now();
        let open = [Open { id: 1, name: b"fish.png".to_vec(), here: Vec::new() }];
        let (ask, hello) = (wire::encode(&Message::Ask { version: 9 }).unwrap(), wire::encode(&Message::Hello { version: VERSION, name: b"Sam".to_vec() }).unwrap());
        let mut caller = Caller::new(now, true);
        // The question comes byte by byte, is answered whole, and can be asked again.
        for byte in &ask[..5] { assert!(caller.take(now, &[*byte], &open) && caller.out.is_empty()); }
        for _ in 0..2 {
            assert!(caller.take(now, &ask[if caller.bytes.is_empty() { 0 } else { 5 }..], &open));
            let answer = std::mem::take(&mut caller.out);
            assert_eq!(wire::decode(&answer), Ok(Some((Message::Answer { version: VERSION, drawings: open.to_vec() }, answer.len()))));
        }
        // A join goes on to the session as it came.
        assert!(caller.take(now, &hello, &open) && caller.joins && caller.bytes == hello);
        // One with another version is told why, and is no join, so that no session begins for it.
        for (version, why) in [(VERSION - 1, "this session needs the newer Gus Kit"), (VERSION + 1, "the host needs the newer Gus Kit")] {
            let mut caller = Caller::new(now, true);
            let hello = wire::encode(&Message::Hello { version, name: b"Sam".to_vec() }).unwrap();
            assert!(caller.take(now, &hello, &open) && caller.take(now, b"more", &open) && caller.refused && !caller.joins);
            assert_eq!(wire::decode(&caller.out), Ok(Some((Message::JoinRefused { reason: why.into() }, caller.out.len()))));
        }
        // Two questions without room for an answer, what is no question, and one that never ends.
        let twice = [&ask[..], &ask].concat();
        let long = [&[0xbc, 1, 255, 255][..], &[7; LONGEST]].concat();
        for wrong in [&twice[..], b"GET / HTTP/1.1\r\n", &wire::encode(&Message::Bye).unwrap(), &long] { assert!(!Caller::new(now, true).take(now, wrong, &open)); }
        // Whoever the file does not name may at most join.
        assert!(!Caller::new(now, false).take(now, &ask, &open));
        assert!(Caller::new(now, false).take(now, &hello, &open));
    }
}
