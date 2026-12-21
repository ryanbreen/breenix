#![allow(dead_code, unused_variables)] // Used by the injected production paths after the fix.

use std::{
    cell::RefCell,
    io,
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Connect(Fd),
    Accept { listener: Fd, accepted: Fd },
    SetNodelay(Fd, i32),
    Write(Fd),
}
thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn record(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fd(i32);
impl Fd {
    fn raw(self) -> u64 {
        self.0 as u64
    }
    fn from_raw(raw: u64) -> Self {
        Self(raw as i32)
    }
}
const CONNECTED: Fd = Fd(41);
const LISTENER: Fd = Fd(52);
const ACCEPTED: Fd = Fd(63);

unsafe fn setsockopt(fd: i32, level: i32, name: i32, value: *const u8, length: u32) -> i32 {
    assert_eq!((level, name, length), (6, 1, 4));
    let on = unsafe { value.cast::<i32>().read_unaligned() };
    record(Event::SetNodelay(Fd(fd), on));
    0
}

#[derive(Default)]
struct SockAddrIn;
impl SockAddrIn {
    fn new(_: [u8; 4], _: u16) -> Self {
        Self
    }
}

struct TcpStream(Fd);
impl TcpStream {
    fn connect(_: &SockAddrIn) -> Result<Self, ()> {
        record(Event::Connect(CONNECTED));
        Ok(Self(CONNECTED))
    }
    fn fd(&self) -> Fd {
        self.0
    }
    fn into_raw_fd(self) -> Fd {
        self.0
    }
}

/// The server's side: std's listener and stream, as sshd uses them.
struct Listener(Fd);
impl Listener {
    fn accept(&self) -> io::Result<(ServerStream, SocketAddr)> {
        record(Event::Accept {
            listener: self.0,
            accepted: ACCEPTED,
        });
        Ok((ServerStream(ACCEPTED), SocketAddr::from((Ipv4Addr::LOCALHOST, 50022))))
    }
}

struct ServerStream(Fd);
impl ServerStream {
    fn set_nodelay(&self, on: bool) -> io::Result<()> {
        record(Event::SetNodelay(self.0, i32::from(on)));
        Ok(())
    }
    fn into_raw_fd(self) -> i32 {
        self.0 .0
    }
}

mod libbreenix {
    pub mod ssh {
        #[derive(Debug)]
        pub enum SshError {
            Auth,
        }
    }
    pub mod errno {
        #[derive(Debug)]
        pub enum Errno {
            EAGAIN,
        }
    }
    pub mod error {
        #[derive(Debug)]
        pub enum Error {
            Os(super::errno::Errno),
        }
    }
}
mod socket {
    use super::*;
    pub fn accept(
        listener: Fd,
        _: Option<&mut SockAddrIn>,
    ) -> Result<Fd, libbreenix::error::Error> {
        record(Event::Accept {
            listener,
            accepted: ACCEPTED,
        });
        Ok(ACCEPTED)
    }
}
struct HostKey;
mod account {
    pub struct FileAuthorizer;
    impl FileAuthorizer {
        pub fn new(_: &str) -> Self {
            Self
        }
    }
}
struct Refusals {
    files: account::FileAuthorizer,
    pubkey: bool,
    user: Option<String>,
}
fn record_refusal(_: Ipv4Addr, _: &str) {}
enum AuthChoice {
    Password(String),
    PublicKey { wrong_key: bool },
}
enum ClientAuthMethod<'a> {
    Password(&'a str),
    PublicKey {
        identity: &'a (),
        wrong_signer: bool,
    },
}

struct ClientSession(Fd);
impl ClientSession {
    fn new(fd: Fd) -> Self {
        Self(fd)
    }
    fn handshake_with_auth_and_host_key(
        &mut self,
        _: &str,
        _: ClientAuthMethod<'_>,
        _: impl FnOnce(()) -> bool,
    ) -> Result<(), libbreenix::ssh::SshError> {
        record(Event::Write(self.0));
        Ok(())
    }
}

struct ServerSession(Fd);
impl ServerSession {
    fn new(fd: Fd, _: &HostKey, _: &mut Refusals) -> Self {
        Self(fd)
    }
    fn handshake(&mut self) -> Result<&'static str, ()> {
        record(Event::Write(self.0));
        Ok("bench")
    }
}

fn known_host_id(_: &str, _: u16, _: Option<&str>) -> String {
    String::new()
}
fn default_identity() -> String {
    String::new()
}
fn load_identity(_: &str) {}
fn verify_or_pin_known_host(_: &str, _: &str, _: ()) -> bool {
    true
}

#[test]
fn client_uses_the_connected_fd() {
    struct Options {
        port: u16,
        host: String,
        username: String,
        auth_choice: AuthChoice,
        identity_path: Option<String>,
        known_hosts_path: String,
        host_key_alias: Option<String>,
    }
    let addr_bytes = [192, 0, 2, 1];
    let opts = Options {
        port: 22,
        host: "peer".into(),
        username: "bench".into(),
        auth_choice: AuthChoice::Password("fixture".into()),
        identity_path: None,
        known_hosts_path: String::new(),
        host_key_alias: None,
    };
    // CLIENT_SETUP
    assert_eq!(
        EVENTS.with_borrow_mut(std::mem::take),
        [
            Event::Connect(CONNECTED),
            Event::SetNodelay(CONNECTED, 1),
            Event::Write(CONNECTED)
        ]
    );
}

fn handle_connection(client: ServerStream, peer: Ipv4Addr, host_key: &HostKey, pubkey: bool) {
    // SERVER_SETUP
}

#[test]
fn daemon_uses_the_accepted_fd() {
    let listener = Listener(LISTENER);
    let lease: Option<()> = None;
    loop {
        // SERVER_ACCEPT
        handle_connection(client, *from.ip(), &HostKey, true);
        break;
    }
    assert_eq!(
        EVENTS.with_borrow_mut(std::mem::take),
        [
            Event::Accept {
                listener: LISTENER,
                accepted: ACCEPTED
            },
            Event::SetNodelay(ACCEPTED, 1),
            Event::Write(ACCEPTED)
        ]
    );
}
