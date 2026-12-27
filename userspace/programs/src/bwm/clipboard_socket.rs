//! Clipboard listener and its bounded set of nonblocking clients.
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::fs::File;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use libbreenix::io::{PollFd, poll_events, status_flags};
use super::{clipboard, clipboard_server::{admit, Connection, MAX_CONNECTIONS}, host_clipboard::Host, session};

const PATH: &str = "/run/bwm/clipboard";
/// There is one only where the host shares its clipboard.
const HOST: &str = "/dev/host-clipboard";
const EIO: i32 = 5;
const SOL_SOCKET: i32 = 1;
const SO_PEERCRED: i32 = 17;
unsafe extern "C" { fn getsockopt(fd: i32, level: i32, name: i32, value: *mut u8, length: *mut u32) -> i32; }

pub struct Server { listener: UnixListener, clients: Vec<Connection<UnixStream>>, store: clipboard::Store, host: Option<Host<File>> }
impl Server {
    pub fn open() -> io::Result<Self> {
        super::display_socket::runtime_dir()?;
        match std::fs::remove_file(PATH) { Ok(()) => (), Err(e) if e.kind() == ErrorKind::NotFound => (), Err(e) => return Err(e) }
        let listener = UnixListener::bind(PATH)?;
        std::fs::set_permissions(PATH, std::fs::Permissions::from_mode(0o666))?;
        listener.set_nonblocking(true)?;
        let host = File::options().read(true).write(true).custom_flags(status_flags::O_NONBLOCK).open(HOST);
        let host = match host {
            Ok(port) => Some(Host::new(port)),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => { eprintln!("[bwm] {HOST}: {e}"); None }
        };
        Ok(Self { listener, clients: Vec::new(), store: clipboard::Store::new(), host })
    }
    pub fn append_poll(&self, fds: &mut Vec<PollFd>) {
        if self.clients.len() < MAX_CONNECTIONS { fds.push(PollFd { fd: self.listener.as_raw_fd(), events: poll_events::POLLIN, revents: 0 }); }
        for client in &self.clients {
            fds.push(PollFd { fd: client.stream().as_raw_fd(), events: if client.wants_write() { poll_events::POLLOUT } else if client.waiting() { 0 } else { poll_events::POLLIN }, revents: 0 });
        }
        if let Some(host) = &self.host {
            fds.push(PollFd { fd: host.stream().as_raw_fd(), events: poll_events::POLLIN | if host.wants_write() { poll_events::POLLOUT } else { 0 }, revents: 0 });
        }
    }
    pub fn deadline(&self) -> Option<u64> {
        self.clients.iter().map(|c| c.deadline()).chain(self.host.as_ref().and_then(|h| h.deadline())).min()
    }
    pub fn service(&mut self, fds: &[PollFd], now: u64) {
        let find = |fd| fds.iter().find(|p| p.fd == fd).map_or(0, |p| p.revents);
        if let Some(host) = &mut self.host {
            let events = find(host.stream().as_raw_fd());
            if let Err(e) = host.advance(events & !poll_events::POLLOUT != 0, events & poll_events::POLLOUT != 0, &mut self.store) {
                eprintln!("[bwm] {HOST}: {e}");
                self.host = None;
                if self.store.outside() { self.store.give_way(false); }
                let lost = clipboard::Reply::error(-EIO, self.store.serial());
                self.clients.iter_mut().filter(|c| c.waiting()).for_each(|c| c.answer(&lost));
            }
        }
        for client in &mut self.clients {
            let events = find(client.stream().as_raw_fd());
            let mut progressed = false;
            if events & (poll_events::POLLIN | poll_events::POLLHUP | poll_events::POLLOUT) != 0 {
                let result = client.advance(events & (poll_events::POLLIN | poll_events::POLLHUP) != 0, events & poll_events::POLLOUT != 0, &mut self.store, |pid, id| {
                    let mut list = Vec::new();
                    session::list_windows(&mut list).is_ok() && list.iter().any(|w| w.id == id && w.owner_pid == pid)
                });
                match result { Ok(moved) => progressed = moved, Err(_) => client.close() }
            }
            client.idle(now, progressed);
        }
        self.clients.retain(|c| {
            let events = find(c.stream().as_raw_fd());
            c.retained(events & poll_events::POLLHUP != 0, events & (poll_events::POLLERR | poll_events::POLLNVAL) != 0)
        });
        if let Some(host) = &mut self.host { host.serve(&mut self.store, &mut self.clients, now); }
        if find(self.listener.as_raw_fd()) & poll_events::POLLIN != 0 && self.clients.len() < MAX_CONNECTIONS {
            if let Ok((stream, _)) = self.listener.accept() {
                let mut credentials = [0u32; 3]; let mut len = 12u32;
                let ok = unsafe { getsockopt(stream.as_raw_fd(), SOL_SOCKET, SO_PEERCRED, credentials.as_mut_ptr().cast(), &mut len) } == 0 && len == 12;
                let pid = credentials[0];
                let mut list = Vec::new();
                let owns_window = ok && session::list_windows(&mut list).is_ok() && list.iter().any(|w| w.owner_pid == pid);
                if admit(self.clients.iter().map(|c| c.peer()), pid, owns_window) && stream.set_nonblocking(true).is_ok() {
                    self.clients.push(Connection::accepted(stream, pid, now));
                }
            }
        }
    }
}
