//! The user group, the people who draw together: a small text file names them and their computers, and each of the others
//! is asked every two seconds which drawings are open there.
//!
//! One line is one member: a name to show, and a host, with a port if it is not 7890. The user's own line has
//! `localhost`. The user's file goes before the system-wide one, also when it is empty, and without either all this rests.
//!
//! Each member has a thread of its own that looks the name up, keeps one connection, and asks on it (`Message::Ask`).
//! So one that does not answer holds up neither the window nor the others.
use libcollab::{endpoint::COLLAB_PORT, host::VERSION, wire::{self, Message, Open, MAX_NAME}};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

/// What a member said last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Said {
    /// Nothing: the computer or its Gus Kit is off.
    #[default] Away,
    /// It speaks another version of the protocol.
    Other(u16),
    Open(Vec<Open>),
}
#[derive(Default)]
struct Heard {
    said: Said,
    /// What the name stands for, and which of those answered last.
    addresses: Vec<[u8; 4]>,
    answers: Option<[u8; 4]>,
}
#[derive(Default)]
struct Shared { heard: Mutex<Vec<Heard>> }
impl Shared {
    fn heard(&self) -> MutexGuard<'_, Vec<Heard>> { self.heard.lock().unwrap_or_else(PoisonError::into_inner) }
    fn tell(&self, i: usize, said: Said) { self.heard()[i].said = said; }
}

/// Asks the members, each by its place in the file, as long as the program runs.
#[derive(Default)]
pub struct Asker { shared: Arc<Shared> }
impl Asker {
    pub fn start(members: &[Member]) -> Self {
        let shared = Arc::new(Shared { heard: Mutex::new(members.iter().map(|_| Heard::default()).collect()) });
        for (i, member) in members.iter().enumerate().filter(|(_, m)| !m.is_own()) {
            let (theirs, member) = (shared.clone(), member.clone());
            let started = std::thread::Builder::new().name("guskit-member".into()).spawn(move || ask_on(&theirs, i, &member));
            if let Err(e) = started { eprintln!("Gus Kit: a member is not asked: {e}"); }
        }
        Self { shared }
    }
    pub fn said(&self) -> Vec<Said> { self.shared.heard().iter().map(|heard| heard.said.clone()).collect() }
    /// Where a member's Gus Kit is: of the addresses that the name stands for, the one that answered last.
    pub fn address(&self, i: usize) -> Option<[u8; 4]> { self.shared.heard().get(i)?.answers }
    /// Whether one of the names in the file stands for that address.
    pub fn knows(&self, address: [u8; 4]) -> bool { self.shared.heard().iter().any(|heard| heard.addresses.contains(&address)) }
    #[cfg(test)]
    pub fn told(said: Vec<(Said, [u8; 4])>) -> Self {
        let heard = said.into_iter().map(|(said, address)| Heard { said, addresses: vec![address], answers: Some(address) }).collect();
        Self { shared: Arc::new(Shared { heard: Mutex::new(heard) }) }
    }
}

fn ask_on(shared: &Shared, i: usize, member: &Member) {
    let (mut line, mut looked, mut late) = (None::<Line>, None::<Instant>, false);
    loop {
        let began = Instant::now();
        let mut places = Vec::new();
        if line.is_none() {
            let known = shared.heard()[i].addresses.clone();
            // A name keeps its last address until it has another one.
            let addresses = if known.is_empty() || looked.is_none_or(|at| at.elapsed() >= STALE) {
                looked = Some(Instant::now());
                look_up(member).unwrap_or(known)
            } else { known };
            shared.heard()[i].addresses.clone_from(&addresses);
            places = addresses.iter().map(|&address| SocketAddrV4::new(address.into(), member.port)).collect();
        }
        match ask_at(line.take(), &places, LIMIT) {
            Ok((there, said)) => {
                late = false;
                let mut heard = shared.heard();
                (heard[i].said, heard[i].answers) = (said, Some(there.0.ip().octets()));
                line = Some(there);
            }
            Err(why) => {
                // One answer that came late is no reason to take somebody off the list.
                if why == Silence::Gone || late { shared.tell(i, Said::Away); }
                late = why == Silence::Late;
            }
        }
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

/// A connection, and where it goes.
type Line = (SocketAddrV4, TcpStream);

/// Ask on the connection that there is, or else at each place until one answers, which takes at most `limit` at each. One
/// that takes the connection can still have nobody who answers.
fn ask_at(line: Option<Line>, places: &[SocketAddrV4], limit: Duration) -> Result<(Line, Said), Silence> {
    let mut why = Silence::Gone;
    let new = places.iter().filter_map(|&at| Some((at, TcpStream::connect_timeout(&at.into(), limit).ok()?)));
    for (at, mut stream) in line.into_iter().chain(new) {
        match ask(&mut stream, Instant::now() + limit) {
            Ok(said) => return Ok(((at, stream), said)),
            Err(Silence::Late) => why = Silence::Late,
            Err(Silence::Gone) => {}
        }
    }
    Err(why)
}
/// Ask once. QEMU takes a connection for a guest that has nobody there, so an answer alone counts.
fn ask(line: &mut TcpStream, until: Instant) -> Result<Said, Silence> {
    line.write_all(&wire::encode(&Message::Ask { version: VERSION }).map_err(|_| Silence::Gone)?).map_err(|_| Silence::Gone)?;
    let (mut bytes, mut part) = (Vec::new(), [0; 1024]);
    loop {
        match wire::decode(&bytes) {
            Ok(Some((Message::Answer { version, drawings }, _))) => return Ok(if version == VERSION { Said::Open(drawings) } else { Said::Other(version) }),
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
    use std::net::TcpListener;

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
        let address = listener.local_addr().unwrap();
        let open = vec![Open { id: 1, name: b"fish.png".to_vec(), here: vec![b"Sam".to_vec()] }];
        let frames = [wire::encode(&Message::Answer { version: VERSION, drawings: open.clone() }).unwrap(), wire::encode(&Message::Answer { version: VERSION + 1, drawings: Vec::new() }).unwrap()];
        let answers = std::thread::spawn(move || {
            let (mut line, _) = listener.accept().unwrap();
            let mut question = [0; 6];
            for frame in frames {
                line.read_exact(&mut question).unwrap();
                // The answer can come in parts.
                for part in frame.chunks(5) { line.write_all(part).unwrap(); }
            }
            let (silent, _) = listener.accept().unwrap();
            drop(listener.accept().unwrap());
            drop(silent);
        });
        let within = |ms| Instant::now() + Duration::from_millis(ms);
        let mut line = TcpStream::connect(address).unwrap();
        assert_eq!(ask(&mut line, within(5000)), Ok(Said::Open(open)));
        assert_eq!(ask(&mut line, within(5000)), Ok(Said::Other(VERSION + 1)));
        let mut silent = TcpStream::connect(address).unwrap();
        assert_eq!(ask(&mut silent, within(50)), Err(Silence::Late));
        assert_eq!(ask(&mut TcpStream::connect(address).unwrap(), within(5000)), Err(Silence::Gone));
        answers.join().unwrap();
    }
    /// A name stands for three places: nobody is at the first, the second takes the connection and says nothing, and the
    /// third answers. A drawing is opened at the one that answered, which is asked again on the same connection.
    #[test]
    fn the_place_that_answers_is_the_member_s() {
        let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
        let at = |listener: &TcpListener| match listener.local_addr().unwrap() { SocketAddr::V4(at) => at, SocketAddr::V6(_) => unreachable!() };
        let (nobody, silent, there) = (at(&bind()), bind(), bind());
        let places = [nobody, at(&silent), at(&there)];
        let answers = std::thread::spawn(move || {
            let (mut line, _) = there.accept().unwrap();
            for _ in 0..2 {
                line.read_exact(&mut [0; 6]).unwrap();
                line.write_all(&wire::encode(&Message::Answer { version: VERSION, drawings: Vec::new() }).unwrap()).unwrap();
            }
        });
        let limit = Duration::from_millis(300);
        let (line, said) = ask_at(None, &places, limit).unwrap();
        assert_eq!((line.0, said), (places[2], Said::Open(Vec::new())));
        assert_eq!(ask_at(Some(line), &[], limit).unwrap().0.0, places[2]);
        answers.join().unwrap();
        assert_eq!(ask_at(None, &places[..2], limit).unwrap_err(), Silence::Late);
        assert_eq!(ask_at(None, &places[..1], limit).unwrap_err(), Silence::Gone);
    }
}
