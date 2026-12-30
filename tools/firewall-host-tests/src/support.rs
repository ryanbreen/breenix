//! A kernel's end of nftables without the kernel, and messages and packets by
//! hand.

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use crate::log::Line;
use crate::nfnetlink::{answer, Asker, Holder, Reply};
use crate::ruleset::{Hook, Ruleset};
use crate::run::{run, transport, Around, Device, Outcome, Packet, To};
use crate::track::Seen;
use crate::wire::Writer;

/// Debian's nft 1.1.3 sends this for `fixtures/server.nft`.
pub const SERVER: &[u8] = include_bytes!("../fixtures/server.batch");
/// Linux lists this of it to the same nft.
pub const SERVER_LIST: &[u8] = include_bytes!("../fixtures/server.list");

pub const TCP: u8 = 6;
pub const UDP: u8 = 17;

pub struct Kernel {
    pub rules: Mutex<Arc<Ruleset>>,
    pub now: Cell<u64>,
    pub heard: bool,
}

impl Holder for Kernel {
    fn current(&self) -> Arc<Ruleset> {
        self.rules.lock().unwrap().clone()
    }

    fn put(&self, next: Ruleset) -> Result<(), i32> {
        *self.rules.lock().unwrap() = Arc::try_new(next).map_err(|_| crate::errno::ENOMEM)?;
        Ok(())
    }

    fn now(&self) -> u64 {
        self.now.get()
    }

    fn is_heard(&self) -> bool {
        self.heard
    }
}

/// One message of an answer: its kind, its flags, and what follows its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub kind: u16,
    pub flags: u16,
    pub sequence: u32,
    pub body: Vec<u8>,
}

pub fn said(data: &[u8]) -> Vec<Said> {
    let mut list = Vec::new();
    let mut rest = data;
    while rest.len() >= 16 {
        let len = u32::from_ne_bytes(rest[..4].try_into().unwrap()) as usize;
        let half = |at: usize| u16::from_ne_bytes([rest[at], rest[at + 1]]);
        list.push(Said {
            kind: half(4),
            flags: half(6),
            sequence: u32::from_ne_bytes(rest[8..12].try_into().unwrap()),
            body: rest[16..len].to_vec(),
        });
        rest = &rest[len.next_multiple_of(4).min(rest.len())..];
    }
    assert!(rest.is_empty());
    list
}

/// The attributes in `data` by their kinds, without the bit of nesting.
pub fn attributes(data: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut list = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let len = usize::from(u16::from_ne_bytes([rest[0], rest[1]]));
        list.push((u16::from_ne_bytes([rest[2], rest[3]]) & 0x3fff, rest[4..len].to_vec()));
        rest = &rest[len.next_multiple_of(4).min(rest.len())..];
    }
    list
}

pub fn asker() -> Asker {
    Asker { port: 77, pid: 5, name: *b"nft\0\0\0\0\0\0\0\0\0\0\0\0\0", cap_ack: false, ext_ack: true, may: true, busy: false }
}

impl Kernel {
    pub fn new() -> Self {
        Self { rules: Mutex::new(Arc::new(Ruleset::default())), now: Cell::new(1_000_000), heard: false }
    }

    /// One with the rules of `SERVER`.
    pub fn server() -> Self {
        let kernel = Self::new();
        assert_eq!(kernel.faults(SERVER), []);
        kernel
    }

    pub fn send(&self, data: &[u8]) -> Reply {
        answer(data, &asker(), self).unwrap()
    }

    /// The faults that come of `data`: whose message, what, and where.
    pub fn faults(&self, data: &[u8]) -> Vec<(u32, i32, u32)> {
        let reply = self.send(data);
        let mut faults = Vec::new();
        for Said { kind, flags, sequence, body } in reply.answers.iter().flat_map(|data| said(data)) {
            let errno = -i32::from_ne_bytes(body[..4].try_into().unwrap());
            if kind == 2 && errno != 0 {
                let at = if flags & 0x200 != 0 { u32::from_ne_bytes(body[body.len() - 4..].try_into().unwrap()) } else { 0 };
                faults.push((sequence, errno, at));
            }
        }
        faults
    }

    /// The whole of a list, and in how many datagrams it came.
    pub fn list(&self, request: &[u8], room: usize) -> (Vec<Said>, usize) {
        let mut dump = self.send(request).dump.unwrap();
        let (mut all, mut count) = (Vec::new(), 0);
        while !dump.is_over() {
            let datagram = dump.next(room).unwrap();
            assert!(datagram.len() <= room || said(&datagram).len() == 1);
            all.extend(said(&datagram));
            count += 1;
        }
        assert_eq!(all.pop().unwrap().kind, 3);
        (all, count)
    }

    pub fn run(&self, hook: Hook, packet: &Packet) -> Outcome {
        self.run_seen(hook, packet, Seen::NOTHING).0
    }

    /// Run a packet of a connection in this state, and keep what is logged.
    pub fn run_seen(&self, hook: Hook, packet: &Packet, seen: Seen) -> (Outcome, String) {
        let mut lines = String::new();
        let now = self.now.get() * 1_000_000;
        let mut note = |log: &crate::expr::Log, packet: &Packet, _: Hook| lines += &format!("{}\n", Line { log, packet });
        let mut around = Around { seen, clock: &|| now, cpu: 0, log: &mut note, choice: None };
        let rules = self.current();
        let starts = rules.starts(hook, packet.v6);
        let list = [starts.raw(), starts.before(), starts.after()].concat();
        let outcome = run(&rules, hook, &list, packet, &mut around);
        (outcome, lines)
    }
}

pub fn message(kind: u8, flags: u16, sequence: u32, family: u8, write: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut out = Writer::new();
    let open = out.message(0xa00 | u16::from(kind), 1 | flags, sequence, 0);
    out.put(&[family, 0, 0, 0]);
    write(&mut out);
    out.close(open);
    out.finish().unwrap()
}

/// `messages` between a beginning and an end.
pub fn batch(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Writer::new();
    let end = |out: &mut Writer, kind| {
        let open = out.message(kind, 1, 0, 0);
        out.put(&[0, 0, 0, 10]);
        out.close(open);
    };
    end(&mut out, 16);
    messages.iter().for_each(|message| out.put(message));
    end(&mut out, 17);
    out.finish().unwrap()
}

pub const CREATE: u16 = 0x400;
pub const APPEND: u16 = 0x800;

pub fn table(sequence: u32) -> Vec<u8> {
    message(0, CREATE, sequence, 1, |out| out.text(1, b"t"))
}

/// A chain of table t, on a hook with a policy to accept or not.
pub fn chain(sequence: u32, name: &str, start: Option<(u32, i32, bool)>) -> Vec<u8> {
    message(3, CREATE, sequence, 1, |out| {
        out.text(1, b"t");
        out.text(3, name.as_bytes());
        if let Some((hook, priority, accepts)) = start {
            let nest = out.nest(4);
            out.u32(1, hook);
            out.u32(2, priority as u32);
            out.end(nest);
            out.u32(5, accepts.into());
            out.text(7, b"filter");
        }
    })
}

/// A rule of table t with the expressions that `write` writes.
pub fn rule(sequence: u32, chain: &str, write: impl FnOnce(&mut Writer)) -> Vec<u8> {
    message(6, CREATE | APPEND, sequence, 1, |out| {
        out.text(1, b"t");
        out.text(2, chain.as_bytes());
        let list = out.nest(4);
        write(out);
        out.end(list);
    })
}

/// One expression.
pub fn expr(out: &mut Writer, name: &str, write: impl FnOnce(&mut Writer)) {
    let element = out.nest(1);
    out.text(1, name.as_bytes());
    let data = out.nest(2);
    write(out);
    out.end(data);
    out.end(element);
}

pub fn value(out: &mut Writer, kind: u16, bytes: &[u8]) {
    let nest = out.nest(kind);
    out.attribute(1, bytes);
    out.end(nest);
}

/// The verdict `code`, to a chain if it is to one.
pub fn verdict(out: &mut Writer, code: i32, to: Option<&str>) {
    expr(out, "immediate", |out| {
        out.u32(1, 0);
        let data = out.nest(2);
        let nest = out.nest(2);
        out.u32(1, code as u32);
        if let Some(to) = to {
            out.text(2, to.as_bytes());
        }
        out.end(nest);
        out.end(data);
    });
}
pub const ACCEPT: i32 = 1;
pub const DROP: i32 = 0;
pub const JUMP: i32 = -3;
pub const GOTO: i32 = -4;

pub const LO: Device = Device { index: 1, name: *b"lo\0\0\0\0\0\0\0\0\0\0\0\0\0\0", kind: 772 };
pub const ETH0: Device = Device { index: 2, name: *b"eth0\0\0\0\0\0\0\0\0\0\0\0\0", kind: 1 };

/// A packet with this in it from the first address to the second.
pub fn ip(from: &str, to: &str, protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::new();
    if let (Ok(from), Ok(to)) = (from.parse::<std::net::Ipv4Addr>(), to.parse::<std::net::Ipv4Addr>()) {
        packet.extend([0x45, 0]);
        packet.extend((20 + payload.len() as u16).to_be_bytes());
        packet.extend([0x12, 0x34, 0x40, 0, 64, protocol, 0, 0]);
        packet.extend(from.octets());
        packet.extend(to.octets());
    } else {
        packet.extend([0x60, 0, 0, 0]);
        packet.extend((payload.len() as u16).to_be_bytes());
        packet.extend([protocol, 64]);
        packet.extend(from.parse::<std::net::Ipv6Addr>().unwrap().octets());
        packet.extend(to.parse::<std::net::Ipv6Addr>().unwrap().octets());
    }
    packet.extend(payload);
    packet
}

pub fn tcp(from: u16, to: u16, flags: u8, sequence: u32, ack: u32, data: usize) -> Vec<u8> {
    let mut segment = [from.to_be_bytes(), to.to_be_bytes()].concat();
    segment.extend(sequence.to_be_bytes());
    segment.extend(ack.to_be_bytes());
    segment.extend([0x50, flags, 0x20, 0, 0, 0, 0, 0]);
    segment.resize(20 + data, b'x');
    segment
}

pub fn udp(from: u16, to: u16, data: usize) -> Vec<u8> {
    let mut datagram = [from.to_be_bytes(), to.to_be_bytes(), (8 + data as u16).to_be_bytes(), [0; 2]].concat();
    datagram.resize(8 + data, b'x');
    datagram
}

/// `bytes` as a packet that goes out at a device.
pub fn leaving(bytes: &[u8], output: Device) -> Packet<'_> {
    Packet { input: Device::default(), output, ..packet(bytes, output) }
}

/// `bytes` as a packet that came in at a device.
pub fn packet(bytes: &[u8], input: Device) -> Packet<'_> {
    let v6 = bytes[0] >> 4 == 6;
    let load = |at: usize, out: &mut [u8]| bytes.get(at..at + out.len()).map(|from| out.copy_from_slice(from)).is_some();
    Packet {
        v6,
        head: bytes,
        body: &[],
        transport: transport(v6, &load),
        len: bytes.len() as u32,
        input,
        output: Device::default(),
        to: To::Host,
    }
}
