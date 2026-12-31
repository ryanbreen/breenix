//! The parts of `linux-calls.rs` about TCP, over the loopback network.
use super::*;

numbers! {
    SOCKET = 198, 41; BIND = 200, 49; LISTEN = 201, 50; ACCEPT4 = 242, 288; CONNECT = 203, 42;
    GETSOCKNAME = 204, 51; SETSOCKOPT = 208, 54; GETSOCKOPT = 209, 55; SHUTDOWN = 210, 48; NANOSLEEP = 101, 35;
}

const TCP: u64 = 6;
const TCP_MAXSEG: u64 = 2;
const TCP_INFO: u64 = 11;

pub fn wait(ms: u64) {
    call(NANOSLEEP, [at(&[ms / 1000, ms % 1000 * 1_000_000]), 0]);
}

/// A socket address of `::1` or `127.0.0.1`, with the port as its bytes are, and its length.
struct Name([u8; 28], u64);

impl Name {
    fn loopback(six: bool) -> Self {
        let mut name = [0; 28];
        if six {
            name[0] = 10;
            name[23] = 1;
            Name(name, 28)
        } else {
            name[0] = 2;
            name[4..8].copy_from_slice(&[127, 0, 0, 1]);
            Name(name, 16)
        }
    }
}

fn socket(six: bool) -> u64 {
    call(SOCKET, [if six { 10 } else { 2 }, 1 | O_CLOEXEC, 0]) as u64
}

/// A socket that listens on a port of the kernel's choice, and its name.
fn listener(six: bool) -> (u64, Name) {
    let (fd, mut name) = (socket(six), Name::loopback(six));
    call(BIND, [fd, at(&name.0), name.1]);
    call(LISTEN, [fd, 5]);
    let mut length = name.1 as u32;
    call(GETSOCKNAME, [fd, at_mut(&mut name.0), at_mut(&mut length)]);
    (fd, name)
}

fn connect(fd: u64, to: &Name) -> i64 {
    call(CONNECT, [fd, at(&to.0), to.1])
}

fn accept(fd: u64) -> u64 {
    call(ACCEPT4, [fd, 0, 0, O_CLOEXEC]) as u64
}

fn set(fd: u64, name: u64, value: i32) -> i64 {
    call(SETSOCKOPT, [fd, TCP, name, at(&value), 4])
}

/// The value of an option that is an int, or the error.
fn get(fd: u64, name: u64) -> i64 {
    let (mut value, mut length) = (0i32, 4u32);
    match call(GETSOCKOPT, [fd, TCP, name, at_mut(&mut value), at_mut(&mut length)]) {
        0 => value.into(),
        error => error,
    }
}

struct Info([u64; 64]);

impl Info {
    fn of(fd: u64) -> Self {
        let mut info = Info([0; 64]);
        let mut length = 512u32;
        show("its figures", call(GETSOCKOPT, [fd, TCP, TCP_INFO, at_mut(&mut info.0), at_mut(&mut length)]));
        show("have at least 232 bytes", (length >= 232).into());
        info
    }

    fn byte(&self, place: usize) -> i64 {
        (self.0[place / 8] >> (8 * (place % 8)) & 0xff) as i64
    }

    fn n(&self, place: usize) -> i64 {
        (self.0[place / 8] >> (8 * (place % 8)) & 0xffff_ffff) as i64
    }

    fn long(&self, place: usize) -> i64 {
        self.0[place / 8] as i64
    }

    fn counts(&self) {
        show("  bytes acknowledged", self.long(120));
        show("  bytes received", self.long(128));
        show("  bytes sent", self.long(200));
        show("  segments with data sent", self.n(156));
        show("  segments with data received", self.n(152));
        show("  sent and not acknowledged", self.n(24));
        show("  not sent", self.n(144));
        show("  sent again", self.n(100) + self.long(208));
        show("  a round trip takes from 1 us to 50 ms", (1..50_000).contains(&self.n(68)).into());
        show("  the timeout is longer", (self.n(8) > self.n(68)).into());
        show("  the window is two segments or more", (self.n(80) >= 2).into());
        show("  the peer has room", (self.n(228) > 30_000).into());
    }
}

/// TCP_MAXSEG and TCP_INFO by tcp(7).
pub fn tcp() {
    for six in [false, true] {
        say(if six { "-- TCP over IPv6\n" } else { "-- TCP over IPv4\n" });
        let fd = socket(six);
        show("the most in a segment", get(fd, TCP_MAXSEG));
        for (what, value) in [("87 bytes", 87), ("88 bytes", 88), ("32767 bytes", 32767), ("32768 bytes", 32768), ("-1", -1)] {
            show(what, set(fd, TCP_MAXSEG, value));
        }
        show("the most in a segment", get(fd, TCP_MAXSEG));
        show("the usual again", set(fd, TCP_MAXSEG, 0));
        show("the most in a segment", get(fd, TCP_MAXSEG));
        show("a value of 2 bytes", call(SETSOCKOPT, [fd, TCP, TCP_MAXSEG, at(&88u32), 2]));
        show("set the figures", set(fd, TCP_INFO, 0));
        let mut short = [0xffu8; 8];
        let mut length = 3u32;
        show("three bytes of them", call(GETSOCKOPT, [fd, TCP, TCP_INFO, at_mut(&mut short), at_mut(&mut length)]));
        show("which is what comes", (length == 3 && short[..4] == [7, 0, 0, 0xff]).into());
        show("to an address that is none", call(GETSOCKOPT, [fd, TCP, TCP_INFO, 8, at_mut(&mut length)]));
        show("the state without a connection", Info::of(fd).byte(0));

        let (waiting, name) = listener(six);
        show("connect", connect(fd, &name));
        let info = Info::of(waiting);
        show("the listener's state", info.byte(0));
        show("one waits", info.n(24));
        show("of at most", info.n(28));
        let peer = accept(waiting);
        show("the state of the connection", Info::of(fd).byte(0));
        show("write", call(WRITE, [fd, at(&buffer()[..1000]), 1000]));
        let mut bytes = [0u8; 2000];
        show("read", call(READ, [peer, at_mut(&mut bytes), 2000]));
        show("answer", call(WRITE, [peer, at(&bytes), 10]));
        show("read", call(READ, [fd, at_mut(&mut bytes), 2000]));
        wait(100);
        say("who connected\n");
        let info = Info::of(fd);
        info.counts();
        show("  SACK and window scales", info.byte(5) & 6);
        show("  last sent and received 100 ms ago or more", (info.n(44) >= 99 && info.n(52) >= 99).into());
        say("who accepted\n");
        Info::of(peer).counts();
        call(SHUTDOWN, [fd, 1]);
        wait(50);
        show("after the FIN", Info::of(fd).byte(0));
        let info = Info::of(peer);
        show("for the peer", info.byte(0));
        show("which received", info.long(128));
        close(peer);
        wait(50);
        show("after both", Info::of(fd).byte(0));
        close(fd);

        show("a listener with smaller segments", set(waiting, TCP_MAXSEG, 600));
        let fd = socket(six);
        show("smaller than the other's", set(fd, TCP_MAXSEG, 900));
        show("connect", connect(fd, &name));
        let peer = accept(waiting);
        // Linux takes 12 bytes of each for the timestamps.
        show("what the connection has", (588..=600).contains(&get(fd, TCP_MAXSEG)).into());
        show("and its peer", (588..=600).contains(&get(peer, TCP_MAXSEG)).into());
        show("a change while it is open", set(fd, TCP_MAXSEG, 200));
        show("changes nothing there", (588..=600).contains(&get(fd, TCP_MAXSEG)).into());
        for fd in [fd, peer, waiting] {
            close(fd);
        }
    }
}
