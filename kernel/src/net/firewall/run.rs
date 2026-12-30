//! Runs a ruleset for a packet.
//!
//! It takes no lock, asks for no memory, and always ends: `ruleset.rs` lets in
//! no rule that goes in a circle, or too deep. A rule whose expression cannot
//! be had of a packet, such as a port of one without a transport header, does
//! not match. Should the ruleset not be as it promises, the packet is dropped.

use core::sync::atomic::Ordering;

use super::expr::{Base, Compare, Ct, Expr, Log, Meta, Nat, Reg, Reject, Translates, Verdict, REGISTERS};
use super::ruleset::{Hook, Ruleset, DEPTH, INET, IPV6};
use super::track::Seen;

/// An interface, or none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub index: u32,
    pub name: [u8; 16],
    /// Its ARPHRD_ number, as netdevice(7) tells it, from the libc crate.
    pub kind: u16,
}

impl Device {
    pub const LOOPBACK: u16 = 772;
    pub const ETHERNET: u16 = 1;
}

/// A packet as rules see it: whole, though its bytes can be in two pieces.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub v6: bool,
    /// Its network header, and what follows that in the same piece.
    pub head: &'a [u8],
    /// The rest of it.
    pub body: &'a [u8],
    /// Its transport protocol, and where that one's header is.
    pub transport: Option<(u8, usize)>,
    /// How long it says it is, or will be.
    pub len: u32,
    pub input: Device,
    pub output: Device,
    pub to: To,
}

/// Whom a packet's link address was for (packet(7), PACKET_HOST and on).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    Host = 0,
    Broadcast = 1,
    Multicast = 2,
}

impl Packet<'_> {
    /// Copy the bytes at `at` to `out`, if there are as many.
    pub fn load(&self, at: usize, out: &mut [u8]) -> bool {
        let Some(end) = at.checked_add(out.len()) else { return false };
        if let Some(bytes) = self.head.get(at..end) {
            out.copy_from_slice(bytes);
            return true;
        }
        if end > self.head.len() + self.body.len() {
            return false;
        }
        for (place, byte) in out.iter_mut().enumerate() {
            let at = at + place;
            *byte = if at < self.head.len() { self.head[at] } else { self.body[at - self.head.len()] };
        }
        true
    }

    /// As many bytes at `at`, or None.
    pub fn bytes<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.load(at, &mut bytes).then_some(bytes)
    }

    /// The bytes there are.
    pub fn there(&self) -> usize {
        self.head.len() + self.body.len()
    }
}

/// The transport protocol, and where its header is, of the packet whose network
/// header is the first that `load` reads. None for a later piece of a packet,
/// which has no such header.
pub fn transport(v6: bool, load: &dyn Fn(usize, &mut [u8]) -> bool) -> Option<(u8, usize)> {
    if !v6 {
        let mut header = [0; 10];
        if !load(0, &mut header) || header[0] < 0x45 || header[0] > 0x4f {
            return None;
        }
        let first = u16::from_be_bytes([header[6], header[7]]) & 0x1fff == 0;
        return first.then_some((header[9], usize::from(header[0] & 15) * 4));
    }
    let mut next = [0];
    if !load(6, &mut next) {
        return None;
    }
    // Each header (RFC 8200 section 4) is 8 bytes at least, of the 65575 that a
    // packet can have.
    let mut at = 40;
    loop {
        let mut header = [0; 4];
        match next[0] {
            // Hop-by-hop options, routing, and destination options.
            0 | 43 | 60 if load(at, &mut header) => at += (usize::from(header[1]) + 1) * 8,
            44 if load(at, &mut header) => {
                if u16::from_be_bytes([header[2], header[3]]) & 0xfff8 != 0 {
                    return None;
                }
                at += 8;
            }
            0 | 43 | 44 | 60 => return None,
            protocol => return Some((protocol, at)),
        }
        next[0] = header[0];
    }
}

/// What a packet's run needs from around it.
pub struct Around<'a> {
    /// What is known of its connection.
    pub seen: Seen,
    /// Nanoseconds that only go up. It is asked when a rule needs it.
    pub clock: &'a dyn Fn() -> u64,
    /// Which processor this is.
    pub cpu: u32,
    pub log: &'a mut dyn FnMut(&Log, &Packet, Hook),
    /// What a rule has the packet's connection translated to.
    pub choice: Option<Choice>,
}

/// A translation, with what a rule had in its registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub what: Translates,
    pub addrs: Option<([u8; 16], [u8; 16])>,
    pub ports: Option<(u16, u16)>,
    pub flags: u32,
}

impl Choice {
    fn of(nat: &Nat, registers: &[u8; REGISTERS]) -> Self {
        let bytes = |at: Reg, len: usize| {
            let mut value = [0; 16];
            if let Some(held) = registers.get(at.at()..at.at() + len) {
                value[..len].copy_from_slice(held);
            }
            value
        };
        let port = |at: Reg| {
            let [high, low, ..] = bytes(at, 2);
            u16::from_be_bytes([high, low])
        };
        let len = if nat.family == IPV6 { 16 } else { 4 };
        let addrs = nat.addrs.map(|(first, last)| (bytes(first, len), bytes(last, len)));
        // A map can have them the wrong way around.
        let ports = nat.ports.map(|(first, last)| (port(first), port(last).max(port(first))));
        Self { what: nat.what, addrs, ports, flags: nat.flags }
    }
}

/// What becomes of the packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accept,
    Drop,
    /// Drop it and tell its sender.
    Reject(Reject),
}

/// Run the chains `starts` of `hook`, one after another until one does not
/// accept, or has the connection translated.
pub fn run(rules: &Ruleset, hook: Hook, starts: &[u32], packet: &Packet, around: &mut Around) -> Outcome {
    for &start in starts {
        let drops = rules.chain(start).and_then(|chain| chain.start).is_none_or(|start| start.drops);
        match walk(rules, start, hook, packet, around) {
            Some(Outcome::Accept) if around.choice.is_some() => break,
            Some(Outcome::Accept) => {}
            None if !drops => {}
            None => return Outcome::Drop,
            Some(outcome) => return outcome,
        }
    }
    Outcome::Accept
}

/// Where a rule goes on, or what it says.
enum Step {
    /// The rule's next expression.
    Next,
    /// The next rule.
    Break,
    Say(Verdict),
    Reject(Reject),
}

/// Run one chain and those that it goes to. None when no rule decides.
fn walk(rules: &Ruleset, start: u32, hook: Hook, packet: &Packet, around: &mut Around) -> Option<Outcome> {
    let mut registers = [0u8; REGISTERS];
    // Where to go on once a chain is done.
    let mut stack = [(0u32, 0usize); DEPTH];
    let (mut depth, mut chain, mut at) = (0, start, 0);
    loop {
        let list = match rules.chain(chain) {
            Some(chain) => &chain.rules,
            None => return Some(Outcome::Drop),
        };
        let mut verdict = Verdict::Return;
        while let Some(rule) = list.get(at) {
            at += 1;
            let mut said = Verdict::Continue;
            for expr in &rule.exprs {
                match step(expr, rules, hook, packet, &mut registers, around) {
                    Step::Next | Step::Say(Verdict::Continue) => {}
                    Step::Break | Step::Say(Verdict::Break) => break,
                    Step::Reject(reject) => return Some(Outcome::Reject(reject)),
                    Step::Say(verdict) => {
                        said = verdict;
                        break;
                    }
                }
            }
            if said != Verdict::Continue {
                verdict = said;
                break;
            }
        }
        match verdict {
            Verdict::Accept => return Some(Outcome::Accept),
            Verdict::Drop => return Some(Outcome::Drop),
            Verdict::Jump(target) => {
                let Some(place) = stack.get_mut(depth) else { return Some(Outcome::Drop) };
                *place = (chain, at);
                depth += 1;
                (chain, at) = (target, 0);
            }
            Verdict::Goto(target) => (chain, at) = (target, 0),
            Verdict::Return | Verdict::Continue | Verdict::Break => {
                // The chain on the hook leaves it to its policy.
                depth = depth.checked_sub(1)?;
                (chain, at) = stack[depth];
            }
        }
    }
}

fn step(
    expr: &Expr,
    rules: &Ruleset,
    hook: Hook,
    packet: &Packet,
    registers: &mut [u8; REGISTERS],
    around: &mut Around,
) -> Step {
    let went = |holds: bool| if holds { Step::Next } else { Step::Break };
    match expr {
        Expr::Payload { base, offset, len, to } => {
            let header = match base {
                Base::Network => 0,
                Base::Transport => match packet.transport {
                    Some((_, at)) => at,
                    None => return Step::Break,
                },
            };
            let Some(out) = registers.get_mut(to.at()..to.at() + usize::from(*len)) else { return Step::Break };
            if !packet.load(header + *offset as usize, out) {
                return Step::Break;
            }
            // A value shorter than its register is followed by zeros.
            clear_after(registers, to.at() + usize::from(*len));
            Step::Next
        }
        Expr::Cmp { op, from, value } => {
            let value = value.bytes();
            let Some(held) = registers.get(from.at()..from.at() + value.len()) else { return Step::Break };
            let order = held.cmp(value);
            went(match op {
                Compare::Equal => order.is_eq(),
                Compare::Different => order.is_ne(),
                Compare::Less => order.is_lt(),
                Compare::AtMost => order.is_le(),
                Compare::More => order.is_gt(),
                Compare::AtLeast => order.is_ge(),
            })
        }
        Expr::Meta { key, to } => {
            let device = match key {
                Meta::Input | Meta::InputName | Meta::InputType => &packet.input,
                _ => &packet.output,
            };
            match key {
                Meta::Length => write(registers, to.at(), &packet.len.to_ne_bytes()),
                Meta::Protocol => {
                    let kind: u16 = if packet.v6 { 0x86dd } else { 0x0800 };
                    write(registers, to.at(), &kind.to_be_bytes());
                }
                Meta::Input | Meta::Output => write(registers, to.at(), &device.index.to_ne_bytes()),
                Meta::InputName | Meta::OutputName => write(registers, to.at(), &device.name),
                Meta::InputType | Meta::OutputType => {
                    if device.index == 0 {
                        return Step::Break;
                    }
                    write(registers, to.at(), &device.kind.to_ne_bytes());
                }
                // The libc crate's NFPROTO_IPV4 and NFPROTO_IPV6.
                Meta::Family => write(registers, to.at(), &[if packet.v6 { 10 } else { 2 }]),
                Meta::Transport => match packet.transport {
                    Some((protocol, _)) => write(registers, to.at(), &[protocol]),
                    None => return Step::Break,
                },
                Meta::PacketType => write(registers, to.at(), &[packet.to as u8]),
                Meta::Cpu => write(registers, to.at(), &around.cpu.to_ne_bytes()),
            }
            Step::Next
        }
        Expr::Ct { key, to } => {
            match key {
                Ct::State => write(registers, to.at(), &around.seen.state.to_ne_bytes()),
                Ct::Direction | Ct::Status => {
                    let Some((reply, status)) = around.seen.entry else { return Step::Break };
                    if *key == Ct::Direction {
                        write(registers, to.at(), &[reply.into()]);
                    } else {
                        write(registers, to.at(), &status.to_ne_bytes());
                    }
                }
            }
            Step::Next
        }
        Expr::Lookup { set, from, map, inverted } => {
            let Some(set) = rules.set(*set) else { return Step::Say(Verdict::Drop) };
            let Some(key) = registers.get(from.at()..from.at() + set.key_len) else { return Step::Break };
            let now = if set.is_timed() { (around.clock)() / 1_000_000 } else { 0 };
            match set.look(key, now) {
                Some(Some(verdict)) if *map => Step::Say(verdict),
                found => went(found.is_some() != *inverted),
            }
        }
        Expr::Verdict(verdict) => Step::Say(*verdict),
        Expr::Range { outside, from, low, high } => {
            let Some(held) = registers.get(from.at()..from.at() + low.bytes().len()) else { return Step::Break };
            went((low.bytes() <= held && held <= high.bytes()) != *outside)
        }
        Expr::Mask { from, to, and, xor } => {
            let mut value = [0; super::expr::VALUE];
            for (place, byte) in value[..and.bytes().len()].iter_mut().enumerate() {
                *byte = registers[(from.at() + place) % REGISTERS] & and.bytes()[place] ^ xor.bytes()[place];
            }
            write(registers, to.at(), &value[..and.bytes().len()]);
            Step::Next
        }
        Expr::Swap { from, to, len, size, .. } => {
            let (len, size) = (usize::from(*len), usize::from(*size));
            let mut value = [0; REGISTERS];
            let (Some(held), Some(out)) = (registers.get(from.at()..from.at() + len), value.get_mut(..len)) else {
                return Step::Break;
            };
            out.copy_from_slice(held);
            // There and back are the same on a machine with the low byte first.
            out.chunks_exact_mut(size.max(1)).for_each(<[u8]>::reverse);
            write(registers, to.at(), &value[..len]);
            Step::Next
        }
        Expr::Set { to, value } => {
            write(registers, to.at(), value.bytes());
            Step::Next
        }
        Expr::Counter { packets, bytes } => {
            packets.fetch_add(1, Ordering::Relaxed);
            bytes.fetch_add(packet.len.into(), Ordering::Relaxed);
            Step::Next
        }
        Expr::Limit(limit) => went(limit.holds(packet.len, (around.clock)())),
        Expr::Log(log) => {
            (around.log)(log, packet, hook);
            Step::Next
        }
        Expr::Reject(reject) => Step::Reject(*reject),
        Expr::Nat(nat) if nat.family != INET && (nat.family == IPV6) != packet.v6 => Step::Break,
        Expr::Nat(nat) => {
            around.choice = Some(Choice::of(nat, registers));
            Step::Say(Verdict::Accept)
        }
    }
}

/// Put a value in the registers, with zeros after it to the end of its last
/// one.
fn write(registers: &mut [u8; REGISTERS], at: usize, value: &[u8]) {
    if let Some(place) = registers.get_mut(at..at + value.len()) {
        place.copy_from_slice(value);
        clear_after(registers, at + value.len());
    }
}

fn clear_after(registers: &mut [u8; REGISTERS], end: usize) {
    if let Some(rest) = registers.get_mut(end..end.next_multiple_of(4)) {
        rest.fill(0);
    }
}
