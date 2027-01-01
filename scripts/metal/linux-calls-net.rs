//! The parts of `linux-calls.rs` about TCP, over the loopback network, and about TASKSTATS, over
//! generic netlink.
use super::*;

numbers! {
    SOCKET = 198, 41; BIND = 200, 49; LISTEN = 201, 50; ACCEPT4 = 242, 288; CONNECT = 203, 42;
    GETSOCKNAME = 204, 51; SETSOCKOPT = 208, 54; GETSOCKOPT = 209, 55; SHUTDOWN = 210, 48; NANOSLEEP = 101, 35;
    SENDTO = 206, 44; SETPRIORITY = 140, 141;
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

/// The value of the first attribute `kind` in `data`.
fn attribute(mut data: &[u8], kind: u16) -> &[u8] {
    while data.len() >= 4 {
        let length = usize::from(u16::from_ne_bytes([data[0], data[1]]));
        if length < 4 || length > data.len() {
            break;
        }
        if u16::from_ne_bytes([data[2], data[3]]) & 0x3fff == kind {
            return &data[4..length];
        }
        data = &data[((length + 3) & !3).min(data.len())..];
    }
    &[]
}

fn word(data: &[u8], place: usize) -> i64 {
    data.get(place..place + 4).map_or(-1, |part| u32::from_ne_bytes([part[0], part[1], part[2], part[3]]).into())
}

/// Ask generic netlink, and get what follows the header of its answer, or its error.
fn ask(fd: u64, family: u16, command: u8, attributes: &[(u16, &[u8])]) -> Result<&'static [u8], i64> {
    let mut message = [0u8; 128];
    let mut length = 20;
    for (kind, value) in attributes {
        message[length..length + 2].copy_from_slice(&(value.len() as u16 + 4).to_ne_bytes());
        message[length + 2..length + 4].copy_from_slice(&kind.to_ne_bytes());
        message[length + 4..length + 4 + value.len()].copy_from_slice(value);
        length += 4 + ((value.len() + 3) & !3);
    }
    message[..4].copy_from_slice(&(length as u32).to_ne_bytes());
    message[4..6].copy_from_slice(&family.to_ne_bytes());
    message[6] = 1;
    message[16] = command;
    message[17] = 1;
    call(SENDTO, [fd, at(&message), length as u64, 0, 0, 0]);
    let bytes = buffer();
    let got = call(READ, [fd, at_mut(bytes), 8192]);
    if got < 20 {
        return Err(got);
    }
    // NLMSG_ERROR has the number of the error after the header.
    if bytes[4] == 2 && bytes[5] == 0 {
        return Err(word(bytes, 16) as i32 as i64);
    }
    Ok(&bytes[16..got as usize])
}

fn told(what: &str, answer: Result<&[u8], i64>) {
    show(what, answer.map_or_else(|error| error, |_| 1));
}

/// What the kernel's documentation has in Documentation/accounting of `taskstats`.
pub fn delays() {
    say("-- taskstats\n");
    const PID: u16 = 1;
    const TGID: u16 = 2;
    let open = || call(SOCKET, [16, 3 | O_CLOEXEC | O_NONBLOCK, 16]) as u64;
    let fd = open();
    let Ok(answer) = ask(fd, 16, 3, &[(2, b"TASKSTATS\0")]) else { return say("there is no such family\n") };
    let family = attribute(&answer[4..], 1);
    let family = u16::from_ne_bytes([family[0], family[1]]);
    show("the family's version", word(attribute(&answer[4..], 3), 0));
    show("its first request", word(attribute(attribute(attribute(&answer[4..], 6), 1), 1), 0));
    // Another bit says that the kernel tells which attributes it reads.
    show("and who may", word(attribute(attribute(attribute(&answer[4..], 6), 1), 2), 0) & 7);
    told("the family by its number", ask(fd, 16, 3, &[(1, &family.to_ne_bytes())]));
    told("a family that is none", ask(fd, 16, 3, &[(2, b"none\0")]));
    let own = call(GETPID, []) as u32;
    call(SETPRIORITY, [0, 0, 3]);
    for (what, kind, both) in [("a thread\n", PID, 4), ("a process\n", TGID, 5)] {
        say(what);
        let answer = match ask(fd, family, 1, &[(kind, &own.to_ne_bytes())]) {
            Ok(answer) => answer,
            Err(error) => {
                show("  none", error);
                continue;
            }
        };
        show("  the answer's command", answer[0].into());
        let both = attribute(&answer[4..], both);
        show("  whose", i64::from(word(attribute(both, kind), 0) == own.into()));
        let record = attribute(both, 3);
        show("  a version of 14 or later", i64::from(record.len() >= 432 && record[0] >= 14));
        if record.len() < 432 {
            continue;
        }
        let long = |place: usize| word(record, place) | word(record, place + 4) << 32;
        show("  the exit code", word(record, 4));
        show("  nice", record[9].into());
        show("  the name is there", i64::from(&record[80..92] == b"linux-calls\0"));
        show("  the policy", record[112].into());
        show("  the user", word(record, 120));
        show("  the group", word(record, 124));
        show("  the PID is its own", i64::from(word(record, 128) == own.into()));
        show("  the process is its own", i64::from(word(record, 368) == own.into()));
        show("  has a parent", i64::from(word(record, 132) > 0));
        show("  began after 2026", i64::from(word(record, 136) > 1_767_225_600 && long(344) == word(record, 136)));
        show("  ran", i64::from(long(64) > 0 && long(72) > 0 && long(152) + long(160) > 0));
        show("  faults", i64::from(long(168) > 0));
        show("  the most memory", i64::from(long(200) > 0 && long(208) > 0));
    }
    call(SETPRIORITY, [0, 0, 0]);
    told("a thread that is none", ask(fd, family, 1, &[(PID, &0x3fff_fff0u32.to_ne_bytes())]));
    told("a process that is none", ask(fd, family, 1, &[(TGID, &0x3fff_fff0u32.to_ne_bytes())]));
    told("a thread 0", ask(fd, family, 1, &[(PID, &0u32.to_ne_bytes())]));
    told("nobody", ask(fd, family, 1, &[]));
    told("a number cut short", ask(fd, family, 1, &[(PID, &[1, 0])]));
    told("a request that is none", ask(fd, family, 9, &[(PID, &own.to_ne_bytes())]));
    close(fd);
    ended(beside(0, || {
        call(SETRESUID, [1000, 1000, 1000]);
        let fd = open();
        told("the family, for a user", ask(fd, 16, 3, &[(2, b"TASKSTATS\0")]));
        told("a user of itself", ask(fd, family, 1, &[(PID, &(call(GETPID, []) as u32).to_ne_bytes())]));
    }));
}
