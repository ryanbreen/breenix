//! The user group, the people who draw together: a small text file names them and their computers, and each of the others
//! is looked for every two seconds until there is a line to it (`lines`).
//!
//! One line is one member: a name to show, and a host, with a port if it is not 7890. The user's own line has
//! `localhost`. The user's file goes before the system-wide one, also when it is empty, and without either all this rests.
//!
//! Each member has a thread of its own that looks the name up, connects, and asks (`Message::Ask`). So one that does not
//! answer holds up neither the window nor the others. The thread rests while there is a line.
use libcollab::{endpoint::COLLAB_PORT, host::VERSION, wire::{self, Message, MAX_NAME}};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const SYSTEM: &str = "/etc/breenix/guskit-members";
const USER: &str = ".config/breenix/guskit-members";
/// More members than these are left out.
const MOST: usize = 16;
/// How often each is asked, how long an answer may take, and how long an address counts that nobody answers at.
const EVERY: Duration = Duration::from_secs(2);
const LIMIT: Duration = Duration::from_secs(1);
const STALE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member { pub name: String, pub host: String, pub port: u16 }
impl Member {
    /// Whether it is the line of whoever reads the file.
    pub fn is_own(&self) -> bool { self.host.eq_ignore_ascii_case("localhost") }
}

/// The members that a file names, and the numbers of its lines that name none.
pub fn parse(text: &str) -> (Vec<Member>, Vec<usize>) {
    let (mut members, mut wrong) = (Vec::new(), Vec::new());
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() { continue; }
        match member(line) { Some(member) if members.len() < MOST => members.push(member), _ => wrong.push(i + 1) }
    }
    (members, wrong)
}
fn member(line: &str) -> Option<Member> {
    let (name, host) = line.rsplit_once(char::is_whitespace)?;
    let (host, port) = match host.split_once(':') { Some((host, port)) => (host, port.parse().ok().filter(|&port| port != 0)?), None => (host, COLLAB_PORT) };
    let name = name.trim_end();
    (!host.is_empty() && name.len() <= MAX_NAME && !name.contains(char::is_control)).then(|| Member { name: name.into(), host: host.into(), port })
}
/// The members of the user whose home that is.
pub fn read(home: &Path) -> Vec<Member> {
    for file in [home.join(USER), SYSTEM.into()] {
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => { eprintln!("Gus Kit: {}: {e}", file.display()); continue }
        };
        let (members, wrong) = parse(&text);
        for line in wrong { eprintln!("Gus Kit: {}, line {line}: expected a name and a host", file.display()); }
        return members;
    }
    Vec::new()
}

/// What a member's computer said last, while there is no line to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Said {
    /// Nothing: the computer or its Gus Kit is off.
    #[default] Away,
    /// It speaks another version of the protocol.
    Other(u16),
}
/// A connection whose other end answered: the number of the Gus Kit there, and all that came so far.
#[derive(Debug)]
pub struct Found { pub socket: TcpStream, pub key: u64, pub rest: Vec<u8> }

#[derive(Default)]
struct Heard {
    said: Said,
    /// What the name stands for.
    addresses: Vec<[u8; 4]>,
    /// A connection that the window has not taken yet, and whether it has a line to this member.
    found: Option<Found>,
    held: bool,
}
#[derive(Default)]
struct Shared { heard: Mutex<Vec<Heard>>, free: Condvar }
impl Shared {
    fn heard(&self) -> MutexGuard<'_, Vec<Heard>> { self.heard.lock().unwrap_or_else(PoisonError::into_inner) }
}

/// Finds the members, each by its place in the file, as long as the program runs.
#[derive(Default)]
pub struct Asker { shared: Arc<Shared> }
impl Asker {
    /// Look for all of them but the user, whom the others know as `name`, and this Gus Kit by `key`.
    pub fn start(members: &[Member], key: u64, name: &str) -> Self {
        let shared = Arc::new(Shared { heard: Mutex::new(members.iter().map(|_| Heard::default()).collect()), free: Condvar::new() });
        let question = wire::encode(&Message::Ask { version: VERSION, key, name: name.into() }).unwrap_or_default();
        for (i, member) in members.iter().enumerate().filter(|(_, m)| !m.is_own()) {
            let (theirs, member, question) = (shared.clone(), member.clone(), question.clone());
            let started = std::thread::Builder::new().name("guskit-member".into()).spawn(move || look_for(&theirs, i, &member, &question));
            if let Err(e) = started { eprintln!("Gus Kit: a member is not asked: {e}"); }
        }
        Self { shared }
    }
    pub fn said(&self) -> Vec<Said> { self.shared.heard().iter().map(|heard| heard.said).collect() }
    /// The connection to a member that was found, for a line. No other one is looked for until `hold` says so.
    pub fn take(&self, i: usize) -> Option<Found> {
        let mut heard = self.shared.heard();
        let heard = heard.get_mut(i)?;
        let found = heard.found.take()?;
        heard.held = true;
        Some(found)
    }
    /// Whether there is a line to a member, who is looked for only while there is none.
    pub fn hold(&self, i: usize, held: bool) {
        let mut heard = self.shared.heard();
        let Some(heard) = heard.get_mut(i).filter(|heard| heard.held != held) else { return };
        heard.held = held;
        if !held { self.shared.free.notify_all(); }
    }
    /// The members whose name in the file stands for that address.
    pub fn at(&self, address: [u8; 4]) -> Vec<usize> { self.shared.heard().iter().enumerate().filter(|(_, heard)| heard.addresses.contains(&address)).map(|(i, _)| i).collect() }
    #[cfg(test)]
    pub fn told(said: Vec<(Said, [u8; 4])>) -> Self {
        let heard = said.into_iter().map(|(said, address)| Heard { said, addresses: vec![address], ..Heard::default() }).collect();
        Self { shared: Arc::new(Shared { heard: Mutex::new(heard), free: Condvar::new() }) }
    }
}

fn look_for(shared: &Shared, i: usize, member: &Member, question: &[u8]) {
    let (mut looked, mut late) = (None::<Instant>, false);
    loop {
        // While there is a line, everything is said there.
        let mut heard = shared.heard();
        while heard[i].held || heard[i].found.is_some() { heard = shared.free.wait(heard).unwrap_or_else(PoisonError::into_inner); }
        let known = heard[i].addresses.clone();
        drop(heard);
        let began = Instant::now();
        // A name keeps its last address until it has another one.
        let addresses = if known.is_empty() || looked.is_none_or(|at| at.elapsed() >= STALE) {
            looked = Some(began);
            look_up(member).unwrap_or(known)
        } else { known };
        let places: Vec<_> = addresses.iter().map(|&address| SocketAddrV4::new(address.into(), member.port)).collect();
        let answer = ask_at(&places, question, LIMIT);
        let mut heard = shared.heard();
        heard[i].addresses = addresses;
        // One answer that came late is no reason to take somebody off the list.
        let was_late = std::mem::replace(&mut late, answer.as_ref().is_err_and(|why| *why == Silence::Late));
        match answer {
            // The next one is looked for once this one is lost.
            Ok(Answer::Same(found)) => { (heard[i].said, heard[i].found) = (Said::Away, Some(found)); continue; }
            Ok(Answer::Other(version)) => heard[i].said = Said::Other(version),
            Err(why) => if why == Silence::Gone || was_late { heard[i].said = Said::Away; },
        }
        drop(heard);
        std::thread::sleep(EVERY.saturating_sub(began.elapsed()).max(EVERY / 8));
    }
}
fn look_up(member: &Member) -> Option<Vec<[u8; 4]>> {
    let found: Vec<_> = (member.host.as_str(), member.port).to_socket_addrs().ok()?.filter_map(|at| match at { SocketAddr::V4(at) => Some(at.ip().octets()), SocketAddr::V6(_) => None }).collect();
    (!found.is_empty()).then_some(found)
}

/// Why there is no answer: the other side closed the connection, or none came in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Silence { Gone, Late }
/// Who answers: a Gus Kit with this version of the protocol, or with another one.
#[derive(Debug)]
enum Answer { Same(Found), Other(u16) }

/// Ask at each place until one answers, which takes at most `limit` at each. One that takes the connection can still have
/// nobody who answers.
fn ask_at(places: &[SocketAddrV4], question: &[u8], limit: Duration) -> Result<Answer, Silence> {
    let mut why = Silence::Gone;
    for stream in places.iter().filter_map(|&at| TcpStream::connect_timeout(&at.into(), limit).ok()) {
        match ask(stream, question, Instant::now() + limit) {
            Ok(answer) => return Ok(answer),
            Err(Silence::Late) => why = Silence::Late,
            Err(Silence::Gone) => {}
        }
    }
    Err(why)
}
/// Ask once. QEMU takes a connection for a guest that has nobody there, so an answer alone counts.
fn ask(mut line: TcpStream, question: &[u8], until: Instant) -> Result<Answer, Silence> {
    line.write_all(question).map_err(|_| Silence::Gone)?;
    let (mut bytes, mut part) = (Vec::new(), [0; 1024]);
    loop {
        match wire::decode(&bytes) {
            // What it says is open there is the line's to read, with the rest.
            Ok(Some((Message::Answer { version: VERSION, key, .. }, _))) => return Ok(Answer::Same(Found { socket: line, key, rest: bytes })),
            Ok(Some((Message::Answer { version, .. }, _))) => return Ok(Answer::Other(version)),
            Ok(None) => {}
            _ => return Err(Silence::Gone),
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() { return Err(Silence::Late); }
        line.set_read_timeout(Some(left)).map_err(|_| Silence::Gone)?;
        match line.read(&mut part) {
            Ok(0) => return Err(Silence::Gone),
            Ok(n) => bytes.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(Silence::Late),
            Err(_) => return Err(Silence::Gone),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libcollab::wire::{Looks, Open};
    use std::net::TcpListener;

    fn answer(version: u16) -> Vec<u8> {
        let drawings = vec![Open { id: 1, name: b"fish.png".to_vec() }];
        wire::encode(&Message::Answer { version, key: 9, looks: Looks::Mine(1), drawings }).unwrap()
    }
    fn question() -> Vec<u8> { wire::encode(&Message::Ask { version: VERSION, key: 5, name: b"Alex".to_vec() }).unwrap() }
    fn at(listener: &TcpListener) -> SocketAddrV4 { match listener.local_addr().unwrap() { SocketAddr::V4(at) => at, SocketAddr::V6(_) => unreachable!() } }

    #[test]
    fn a_file_names_each_member_with_a_host_and_the_port_that_is_not_the_usual_one() {
        let (members, wrong) = parse("# Who draws together\n\nAlex localhost\nSam Lee\t sams-mac.local:17890  # upstairs\nKim 192.0.2.7\nnobody\nPat pats-mac.local:0\n");
        let member = |name: &str, host: &str, port| Member { name: name.into(), host: host.into(), port };
        assert_eq!(members, [member("Alex", "localhost", 7890), member("Sam Lee", "sams-mac.local", 17890), member("Kim", "192.0.2.7", 7890)]);
        assert_eq!((wrong, members.iter().filter(|m| m.is_own()).count()), (vec![6, 7], 1));
        assert_eq!(parse("Alex localhost\n".repeat(20).as_str()).0.len(), MOST);
    }
    #[test]
    fn a_user_s_file_goes_before_the_system_wide_one_also_when_it_is_empty() {
        let home = std::env::temp_dir().join(format!("guskit-members-{}", std::process::id()));
        std::fs::create_dir_all(home.join(USER).parent().unwrap()).unwrap();
        std::fs::write(home.join(USER), "Alex localhost\n").unwrap();
        assert_eq!(read(&home).len(), 1);
        std::fs::write(home.join(USER), "").unwrap();
        assert!(read(&home).is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
    /// A member answers, speaks another version, takes the connection and says nothing, and closes it.
    #[test]
    fn only_an_answer_counts() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = at(&listener);
        let answers = std::thread::spawn(move || {
            for frame in [answer(VERSION), answer(VERSION + 1)] {
                let (mut line, _) = listener.accept().unwrap();
                line.read_exact(&mut vec![0; question().len()]).unwrap();
                // The answer can come in parts.
                for part in frame.chunks(5) { line.write_all(part).unwrap(); }
            }
            let (silent, _) = listener.accept().unwrap();
            drop(listener.accept().unwrap());
            drop(silent);
        });
        let ask = |ms| ask(TcpStream::connect(address).unwrap(), &question(), Instant::now() + Duration::from_millis(ms));
        // The line reads the answer again, for what is open there.
        assert!(matches!(ask(5000), Ok(Answer::Same(Found { key: 9, rest, .. })) if rest == answer(VERSION)));
        assert!(matches!(ask(5000), Ok(Answer::Other(version)) if version == VERSION + 1));
        assert_eq!(ask(50).unwrap_err(), Silence::Late);
        assert_eq!(ask(5000).unwrap_err(), Silence::Gone);
        answers.join().unwrap();
    }
    /// A name stands for three places: nobody is at the first, the second takes the connection and says nothing, and the
    /// third answers.
    #[test]
    fn the_place_that_answers_is_the_member_s() {
        let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
        let (nobody, silent, there) = (at(&bind()), bind(), bind());
        let places = [nobody, at(&silent), at(&there)];
        let answers = std::thread::spawn(move || {
            let (mut line, _) = there.accept().unwrap();
            line.read_exact(&mut vec![0; question().len()]).unwrap();
            line.write_all(&answer(VERSION)).unwrap();
        });
        let limit = Duration::from_millis(300);
        let Ok(Answer::Same(found)) = ask_at(&places, &question(), limit) else { panic!("no answer") };
        assert_eq!(found.socket.peer_addr().unwrap(), SocketAddr::V4(places[2]));
        answers.join().unwrap();
        assert_eq!(ask_at(&places[..2], &question(), limit).unwrap_err(), Silence::Late);
        assert_eq!(ask_at(&places[..1], &question(), limit).unwrap_err(), Silence::Gone);
    }
    /// The one that is found is had once, and the next one is looked for when its line is lost.
    #[test]
    fn a_member_is_looked_for_while_there_is_no_line() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let member = Member { name: "Sam".into(), host: "127.0.0.1".into(), port: at(&listener).port() };
        let asker = Asker::start(&[member], 5, "Alex");
        let found = |asker: &Asker| loop { if let Some(found) = asker.take(0) { return found; } std::thread::sleep(Duration::from_millis(1)); };
        let accept = || { let (mut line, _) = listener.accept().unwrap(); line.read_exact(&mut vec![0; question().len()]).unwrap(); line.write_all(&answer(VERSION)).unwrap(); line };
        let _first = accept();
        assert_eq!((found(&asker).key, asker.at([127, 0, 0, 1])), (9, vec![0]));
        listener.set_nonblocking(true).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(listener.accept().is_err() && asker.take(0).is_none());
        listener.set_nonblocking(false).unwrap();
        asker.hold(0, false);
        let _second = accept();
        found(&asker);
    }
}
