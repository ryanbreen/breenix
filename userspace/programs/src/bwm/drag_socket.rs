//! The drag socket: what windows ask of the compositor about the pointer (`breengel::drag`).
//! A connection stays open for its process's life and speaks for that process's windows only.
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::PermissionsExt, net::{UnixListener, UnixStream}};
use breengel::{drag::{Request, Requests}, system::drag::PATH};
use libbreenix::io::{PollFd, poll_events};

const MAX_CLIENTS: usize = 64;
const MAX_PER_PEER: usize = 2;
unsafe extern "C" { fn getsockopt(fd: i32, level: i32, name: i32, value: *mut u8, length: *mut u32) -> i32; }

struct Client { stream: UnixStream, peer: u32, input: Requests, output: Vec<u8> }

impl Client {
    /// Take in what has arrived and send what is waiting. An error ends the connection.
    fn advance(&mut self, readable: bool, answer: &mut impl FnMut(u32, u64, Request) -> Option<Vec<u8>>) -> io::Result<()> {
        if readable {
            let mut buf = [0; 16384];
            // A whole offer arrives in one turn; a peer that writes on and on waits for the next.
            for _ in 0..80 {
                match self.stream.read(&mut buf) {
                    Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                    Ok(n) => self.input.push(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::Interrupted => (),
                    Err(e) => return Err(e),
                }
            }
            while let Some((window, request)) = self.input.next().map_err(|_| ErrorKind::InvalidData)? {
                self.output.extend(answer(self.peer, window, request).unwrap_or_default());
            }
        }
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => { self.output.drain(..n); }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

pub struct Server { listener: UnixListener, clients: Vec<Client> }

impl Server {
    pub fn open() -> io::Result<Self> {
        super::display_socket::runtime_dir()?;
        match std::fs::remove_file(PATH) { Ok(()) => (), Err(e) if e.kind() == ErrorKind::NotFound => (), Err(e) => return Err(e) }
        let listener = UnixListener::bind(PATH)?;
        std::fs::set_permissions(PATH, std::fs::Permissions::from_mode(0o666))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, clients: Vec::new() })
    }

    pub fn append_poll(&self, fds: &mut Vec<PollFd>) {
        if self.clients.len() < MAX_CLIENTS { fds.push(PollFd { fd: self.listener.as_raw_fd(), events: poll_events::POLLIN, revents: 0 }); }
        for c in &self.clients {
            let events = if c.output.is_empty() { poll_events::POLLIN } else { poll_events::POLLIN | poll_events::POLLOUT };
            fds.push(PollFd { fd: c.stream.as_raw_fd(), events, revents: 0 });
        }
    }

    /// Serve what `fds` found ready. `answer` takes a request from a process for a window, and
    /// gives the reply's bytes when there is one; `owns` is whether a process has a window here.
    pub fn service(&mut self, fds: &[PollFd], owns: impl Fn(u32) -> bool, mut answer: impl FnMut(u32, u64, Request) -> Option<Vec<u8>>) {
        let events = |fd| fds.iter().find(|p| p.fd == fd).map_or(0, |p| p.revents);
        self.clients.retain_mut(|c| {
            let ready = events(c.stream.as_raw_fd());
            ready == 0 || ready & (poll_events::POLLERR | poll_events::POLLNVAL) == 0
                && c.advance(ready & (poll_events::POLLIN | poll_events::POLLHUP) != 0, &mut answer).is_ok()
        });
        if events(self.listener.as_raw_fd()) & poll_events::POLLIN == 0 { return; }
        let Ok((stream, _)) = self.listener.accept() else { return };
        let (mut credentials, mut len) = ([0u32; 3], 12u32);
        // SOL_SOCKET, SO_PEERCRED.
        // SAFETY: the kernel writes at most `len` bytes into the live array.
        let known = unsafe { getsockopt(stream.as_raw_fd(), 1, 17, credentials.as_mut_ptr().cast(), &mut len) } == 0 && len == 12;
        let peer = credentials[0];
        if known && self.clients.len() < MAX_CLIENTS && self.clients.iter().filter(|c| c.peer == peer).count() < MAX_PER_PEER
            && owns(peer) && stream.set_nonblocking(true).is_ok() {
            self.clients.push(Client { stream, peer, input: Requests::default(), output: Vec::new() });
        }
    }
}
