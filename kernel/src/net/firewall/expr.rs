//! What a rule is made of: nftables' expressions, read from a message and
//! checked once, and written back as a list shows them.
//!
//! A rule's expressions run in turn over 64 bytes of registers, and the first
//! that does not hold ends the rule. `Scope` admits an expression only when its
//! registers are there and were written before it in the same rule, and when
//! the chains and sets that it names are in its table. `run.rs` relies on that.
//!
//! An expression that this kernel does not have is refused with ENOENT, which
//! Linux gives for one whose module is missing, and a part of one with
//! EOPNOTSUPP.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::wire::{copied, Attribute, Attributes, Fault, Writer};
use crate::syscall::errno::{EINVAL, ENODATA, ENOENT, ENOMEM, EOPNOTSUPP, EOVERFLOW, ERANGE};

/// The bytes of the registers that hold data. Register 0 holds the verdict.
pub const REGISTERS: usize = 64;
/// The most bytes that an expression has as a value of its own.
pub const VALUE: usize = 16;
/// The most expressions of a rule.
pub const EXPRESSIONS: usize = 128;
/// The most bytes that a program keeps with an object for itself.
pub const USERDATA: usize = 256;
/// The most bytes of a name with its NUL.
pub const NAME: usize = 256;
const LOG_PREFIX: usize = 128;

/// The attributes of data, and those of a verdict.
const DATA_VALUE: usize = 1;
const DATA_VERDICT: usize = 2;
const VERDICT_CODE: usize = 1;
const VERDICT_CHAIN: usize = 2;
/// The attributes of an expression in a list.
const EXPR_NAME: usize = 1;
const EXPR_DATA: usize = 2;
pub const LIST_ELEM: u16 = 1;

/// A place in the registers, as its first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reg(u8);

impl Reg {
    pub fn at(self) -> usize {
        self.0.into()
    }

    /// The number of the register of 16 bytes that begins here, or else of the
    /// one of 4.
    fn number(self) -> u32 {
        let at = u32::from(self.0);
        if at % 16 == 0 { 1 + at / 16 } else { 8 + at / 4 }
    }
}

/// Bytes to compare with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Value {
    len: u8,
    bytes: [u8; VALUE],
}

impl Value {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len.into()]
    }

    fn read(attribute: Option<Attribute>) -> Result<Self, Fault> {
        let attribute = attribute.ok_or(EINVAL)?;
        let [_, value] = attribute.nested().table::<2>(1 << DATA_VALUE)?;
        let data = value.ok_or(EINVAL)?.data;
        if data.is_empty() {
            return Err(EINVAL.into());
        }
        let mut bytes = [0; VALUE];
        bytes.get_mut(..data.len()).ok_or(EOVERFLOW)?.copy_from_slice(data);
        Ok(Self { len: data.len() as u8, bytes })
    }

    fn write(&self, out: &mut Writer, kind: u16) {
        write_value(out, kind, self.bytes());
    }
}

pub fn write_value(out: &mut Writer, kind: u16, value: &[u8]) {
    let data = out.nest(kind);
    out.attribute(DATA_VALUE as u16, value);
    out.end(data);
}

/// What a rule, or an element of a map, says of a packet. A chain is the number
/// of its place in the ruleset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Drop,
    /// Go on with the rule's next expression, and then the next rule.
    Continue,
    /// Go on with the next rule.
    Break,
    Return,
    Jump(u32),
    Goto(u32),
}

impl Verdict {
    /// The one in `attribute`, which holds data.
    pub fn read(attribute: Attribute, scope: &dyn Names) -> Result<Self, Fault> {
        let [_, _, verdict] = attribute.nested().table::<3>(1 << DATA_VERDICT)?;
        let [_, code, chain] = verdict.ok_or(EINVAL)?.nested().table::<3>(1 << VERDICT_CODE | 1 << VERDICT_CHAIN)?;
        let code = code.ok_or(EINVAL)?.u32()? as i32;
        if !matches!(code, -3 | -4) && chain.is_some() {
            return Err(EINVAL.into());
        }
        let chain = || scope.chain(chain.ok_or(EINVAL)?.text(NAME)?);
        Ok(match code {
            1 => Self::Accept,
            0 => Self::Drop,
            -1 => Self::Continue,
            -2 => Self::Break,
            -3 => Self::Jump(chain()?),
            -4 => Self::Goto(chain()?),
            -5 => Self::Return,
            _ => return Err(EINVAL.into()),
        })
    }

    /// The chain that it goes to.
    pub fn target(self) -> Option<u32> {
        match self {
            Self::Jump(chain) | Self::Goto(chain) => Some(chain),
            _ => None,
        }
    }

    pub fn write(self, out: &mut Writer, kind: u16, names: &dyn Written) {
        let code = match self {
            Self::Accept => 1,
            Self::Drop => 0,
            Self::Continue => -1,
            Self::Break => -2,
            Self::Jump(_) => -3,
            Self::Goto(_) => -4,
            Self::Return => -5,
        };
        let data = out.nest(kind);
        let verdict = out.nest(DATA_VERDICT as u16);
        out.u32(VERDICT_CODE as u16, code as u32);
        if let Some(chain) = self.target() {
            out.text(VERDICT_CHAIN as u16, names.chain_name(chain));
        }
        out.end(verdict);
        out.end(data);
    }
}

/// What a rule being read may name.
pub trait Names {
    /// The place of the chain with this name, which rules can go to. ENOENT
    /// without it, and EOPNOTSUPP for one on a hook.
    fn chain(&self, name: &[u8]) -> Result<u32, Fault>;
    /// The set with this name, or the one that this batch made with this number.
    fn set(&self, name: &[u8], id: Option<u32>) -> Result<Named, Fault>;
}

/// A set, to a rule that looks into it.
#[derive(Clone, Copy, Debug)]
pub struct Named {
    pub place: u32,
    pub key: usize,
    /// It has verdicts.
    pub map: bool,
}

/// The names of what rules go to, for a list.
pub trait Written {
    fn chain_name(&self, place: u32) -> &[u8];
    fn set_name(&self, place: u32) -> &[u8];
}

/// Where a rule is read: the registers that it has written, and its names.
pub struct Scope<'a> {
    pub names: &'a dyn Names,
    /// A bit for each 4 bytes.
    written: u16,
}

impl<'a> Scope<'a> {
    pub fn new(names: &'a dyn Names) -> Self {
        Self { names, written: 0 }
    }

    fn register(attribute: Option<Attribute>, len: usize) -> Result<(Reg, u16), Fault> {
        let at = match attribute.ok_or(EINVAL)?.u32()? as usize {
            // That one is for verdicts alone.
            0 => return Err(EINVAL.into()),
            number @ 1..=4 => (number - 1) * 16,
            number @ 8..=23 => (number - 8) * 4,
            _ => return Err(ERANGE.into()),
        };
        if len == 0 {
            return Err(EINVAL.into());
        }
        if len > REGISTERS - at {
            return Err(ERANGE.into());
        }
        let words = len.div_ceil(4);
        Ok((Reg(at as u8), ((1u32 << words) - 1 << (at / 4)) as u16))
    }

    /// The register that `attribute` names, which gets `len` bytes.
    fn writes(&mut self, attribute: Option<Attribute>, len: usize) -> Result<Reg, Fault> {
        let (register, words) = Self::register(attribute, len)?;
        self.written |= words;
        Ok(register)
    }

    /// The registers of the first and the last of a range, of `len` bytes each:
    /// the same one without a last.
    fn pair(&self, first: Option<Attribute>, last: Option<Attribute>, len: usize) -> Result<Option<(Reg, Reg)>, Fault> {
        if first.is_none() {
            return if last.is_some() { Err(EINVAL.into()) } else { Ok(None) };
        }
        let from = self.reads(first, len)?;
        let to = if last.is_some() { self.reads(last, len)? } else { from };
        Ok(Some((from, to)))
    }

    /// The register that `attribute` names, of which `len` bytes are read.
    fn reads(&self, attribute: Option<Attribute>, len: usize) -> Result<Reg, Fault> {
        let (register, words) = Self::register(attribute, len)?;
        if self.written & words != words {
            return Err(ENODATA.into());
        }
        Ok(register)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meta {
    Length = 0,
    Protocol = 1,
    Input = 4,
    Output = 5,
    InputName = 6,
    OutputName = 7,
    InputType = 8,
    OutputType = 9,
    Family = 15,
    Transport = 16,
    PacketType = 19,
    Cpu = 20,
}

impl Meta {
    fn read(key: u32) -> Option<(Self, usize)> {
        Some(match key {
            0 => (Self::Length, 4),
            1 => (Self::Protocol, 2),
            4 => (Self::Input, 4),
            5 => (Self::Output, 4),
            6 => (Self::InputName, 16),
            7 => (Self::OutputName, 16),
            8 => (Self::InputType, 2),
            9 => (Self::OutputType, 2),
            15 => (Self::Family, 1),
            16 => (Self::Transport, 1),
            19 => (Self::PacketType, 1),
            20 => (Self::Cpu, 4),
            _ => return None,
        })
    }
}

/// What is asked of a packet's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ct {
    State = 0,
    Direction = 1,
    Status = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Network = 1,
    Transport = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare {
    Equal = 0,
    Different = 1,
    Less = 2,
    AtMost = 3,
    More = 4,
    AtLeast = 5,
}

/// The bits of `limit`'s flags, and of `lookup`'s.
const INVERTED: u32 = 1;

/// How much passes a rule in a time. It is a bucket that fills with time, kept
/// as the time when it will be full: `spent` is that time, and a packet that
/// would put it further ahead than `depth` does not pass.
#[derive(Debug)]
pub struct Limit {
    pub rate: u64,
    /// Seconds.
    pub unit: u64,
    pub burst: u32,
    /// It counts bytes, and not packets.
    pub bytes: bool,
    /// It holds for what is over the limit.
    pub over: bool,
    /// All that the bucket holds, in nanoseconds.
    depth: u64,
    spent: AtomicU64,
}

impl Limit {
    fn new(rate: u64, unit: u64, burst: u32, bytes: bool, over: bool) -> Result<Self, Fault> {
        // nft(8): a limit of packets without a burst has one of 5.
        let burst = if burst == 0 && !bytes { 5 } else { burst };
        if rate == 0 {
            return Err(EINVAL.into());
        }
        let holds = if bytes { rate.checked_add(burst.into()).ok_or(EOVERFLOW)? } else { burst.into() };
        let unit_ns = u128::from(unit) * 1_000_000_000;
        let depth = u64::try_from(unit_ns * u128::from(holds) / u128::from(rate)).ok();
        // A time that cannot run over once it is added to the clock's.
        let depth = depth.filter(|&depth| depth < 1 << 62).ok_or(EOVERFLOW)?;
        // A packet of any length has a cost that can be told.
        if unit > 1 << 40 {
            return Err(EOVERFLOW.into());
        }
        Ok(Self { rate, unit, burst, bytes, over, depth, spent: AtomicU64::new(0) })
    }

    /// Whether the rule goes on for a packet of `len` bytes at `now`.
    pub fn holds(&self, len: u32, now: u64) -> bool {
        let amount = if self.bytes { u128::from(len) } else { 1 };
        let cost = u128::from(self.unit) * 1_000_000_000 * amount / u128::from(self.rate);
        let within = |spent: u64| {
            let after = u128::from(spent.max(now)) + cost;
            (after <= u128::from(now) + u128::from(self.depth)).then_some(after as u64)
        };
        let passed = self.spent.fetch_update(Ordering::Relaxed, Ordering::Relaxed, within).is_ok();
        passed != self.over
    }
}

/// What `log` writes, and of what importance.
#[derive(Debug)]
pub struct Log {
    pub prefix: Vec<u8>,
    pub level: u8,
    pub flags: u32,
}

pub const LOG_TCP_SEQUENCE: u32 = 1;
pub const LOG_TCP_OPTIONS: u32 = 2;
pub const LOG_IP_OPTIONS: u32 = 4;
const LOG_FLAGS: u32 = 0x2f;
const LOG_WARNING: u32 = 4;

/// What a sender is told of a packet that is not let in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// A code of the ICMP error "unreachable" in the packet's own family.
    Unreachable(u8),
    Reset,
    /// One of the four codes that both families have.
    Either(u8),
}

/// What is translated of a connection, and to what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Translates {
    Source,
    Destination,
    /// The source, to the address of the interface that it leaves by.
    Masquerade,
    /// The destination, to this host.
    Redirect,
}

/// `snat`, `dnat`, `masquerade`, and `redirect` (nft(8), "NAT STATEMENTS").
#[derive(Clone, Copy, Debug)]
pub struct Nat {
    pub what: Translates,
    /// The family that its addresses are of, or both.
    pub family: u8,
    /// Where the first and the last address of a range are, and the ports.
    pub addrs: Option<(Reg, Reg)>,
    pub ports: Option<(Reg, Reg)>,
    pub flags: u32,
}

// The flags of a translation. The first two are for a list alone.
const NAT_ADDRESSES: u32 = 1;
const NAT_PORTS: u32 = 2;
const NAT_RANDOM: u32 = 4;
pub const NAT_PERSISTENT: u32 = 8;
const NAT_FULLY_RANDOM: u32 = 16;
/// Either has another port than the packet's own.
pub const NAT_ANY_PORT: u32 = NAT_RANDOM | NAT_FULLY_RANDOM;

/// What the chains at some hooks alone can do.
pub const MASQUERADES: u8 = 1;
pub const DISGUISES: u8 = 2;
pub const REDIRECTS: u8 = 4;
pub const REJECTS: u8 = 8;

#[derive(Debug)]
pub enum Expr {
    Meta { key: Meta, to: Reg },
    Ct { key: Ct, to: Reg },
    Payload { base: Base, offset: u32, len: u8, to: Reg },
    Cmp { op: Compare, from: Reg, value: Value },
    Range { outside: bool, from: Reg, low: Value, high: Value },
    Mask { from: Reg, to: Reg, and: Value, xor: Value },
    Swap { from: Reg, to: Reg, to_network: bool, len: u8, size: u8 },
    Set { to: Reg, value: Value },
    Verdict(Verdict),
    Lookup { set: u32, from: Reg, map: bool, inverted: bool },
    Counter { packets: AtomicU64, bytes: AtomicU64 },
    Limit(Box<Limit>),
    Log(Box<Log>),
    Reject(Reject),
    Nat(Nat),
}

/// The attributes of one expression, by their kinds. Each has fewer than 12.
type Parts<'a> = [Option<Attribute<'a>>; 12];

fn number(attribute: Option<Attribute>) -> Result<u32, Fault> {
    attribute.ok_or(EINVAL)?.u32()
}

/// As `number`, and 0 for one that is left out.
fn or_none(attribute: Option<Attribute>) -> Result<u32, Fault> {
    attribute.map_or(Ok(0), |attribute| attribute.u32())
}

/// A length of registers in an attribute.
fn length(attribute: Option<Attribute>) -> Result<usize, Fault> {
    let len = number(attribute)? as usize;
    match len {
        0 => Err(EINVAL.into()),
        1..=REGISTERS => Ok(len),
        _ => Err(ERANGE.into()),
    }
}

/// A fault in a part of an expression is one of the expression in nft's words,
/// unless it is a name's.
fn within<T>(result: Result<T, Fault>, whole: &Attribute) -> Result<T, Fault> {
    result.map_err(|fault| whole.fault(fault.errno))
}

/// The expressions in the list `list`.
pub fn read_list(list: Attribute, scope: &mut Scope) -> Result<Vec<Expr>, Fault> {
    let mut count = 0;
    for element in list.nested().each() {
        // The list of nothing but expressions has one kind of attribute.
        if element?.kind != LIST_ELEM {
            return Err(EINVAL.into());
        }
        count += 1;
    }
    if count > EXPRESSIONS {
        return Err(EINVAL.into());
    }
    let mut exprs = Vec::new();
    exprs.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    for element in list.nested().each() {
        let element = element?;
        exprs.push(within(read(element.nested(), scope), &element)?);
    }
    Ok(exprs)
}

fn read(attributes: Attributes, scope: &mut Scope) -> Result<Expr, Fault> {
    let [_, name, data] = attributes.table::<3>(1 << EXPR_NAME | 1 << EXPR_DATA)?;
    let name = name.ok_or(EINVAL)?.text(32)?;
    let parts = |known: u32| -> Result<Parts, Fault> {
        data.map_or(Ok([None; 12]), |data| data.nested().table(known << 1))
    };
    match name {
        b"meta" => {
            let [_, to, key, ..] = parts(0b11)?;
            let (key, len) = Meta::read(number(key)?).ok_or(EOPNOTSUPP)?;
            Ok(Expr::Meta { key, to: scope.writes(to, len)? })
        }
        b"ct" => {
            let [_, to, key, ..] = parts(0b11)?;
            let (key, len) = match number(key)? {
                0 => (Ct::State, 4),
                1 => (Ct::Direction, 1),
                2 => (Ct::Status, 4),
                _ => return Err(EOPNOTSUPP.into()),
            };
            Ok(Expr::Ct { key, to: scope.writes(to, len)? })
        }
        b"payload" => {
            let [_, to, base, offset, len, ..] = parts(0b1111)?;
            let base = match number(base)? {
                1 => Base::Network,
                2 => Base::Transport,
                _ => return Err(EOPNOTSUPP.into()),
            };
            let len = length(len)?;
            Ok(Expr::Payload { base, offset: number(offset)?, len: len as u8, to: scope.writes(to, len)? })
        }
        b"cmp" => {
            let [_, from, op, value, ..] = parts(0b111)?;
            let op = match number(op)? {
                0 => Compare::Equal,
                1 => Compare::Different,
                2 => Compare::Less,
                3 => Compare::AtMost,
                4 => Compare::More,
                5 => Compare::AtLeast,
                _ => return Err(EINVAL.into()),
            };
            let value = Value::read(value)?;
            Ok(Expr::Cmp { op, from: scope.reads(from, value.len.into())?, value })
        }
        b"range" => {
            let [_, from, op, low, high, ..] = parts(0b1111)?;
            let outside = match number(op)? {
                0 => false,
                1 => true,
                _ => return Err(EINVAL.into()),
            };
            let (low, high) = (Value::read(low)?, Value::read(high)?);
            if low.len != high.len || low.bytes() > high.bytes() {
                return Err(EINVAL.into());
            }
            Ok(Expr::Range { outside, from: scope.reads(from, low.len.into())?, low, high })
        }
        b"bitwise" => {
            let [_, from, to, len, and, xor, op, ..] = parts(0b111111)?;
            if or_none(op)? != 0 {
                return Err(EOPNOTSUPP.into());
            }
            let len = length(len)?;
            let (and, xor) = (Value::read(and)?, Value::read(xor)?);
            if usize::from(and.len) != len || and.len != xor.len {
                return Err(EINVAL.into());
            }
            Ok(Expr::Mask { from: scope.reads(from, len)?, to: scope.writes(to, len)?, and, xor })
        }
        b"byteorder" => {
            let [_, from, to, op, len, size, ..] = parts(0b11111)?;
            let to_network = match number(op)? {
                0 => false,
                1 => true,
                _ => return Err(EINVAL.into()),
            };
            let (len, size) = (length(len)?, number(size)?);
            if !matches!(size, 2 | 4 | 8) || len % size as usize != 0 {
                return Err(EINVAL.into());
            }
            let (from, to) = (scope.reads(from, len)?, scope.writes(to, len)?);
            Ok(Expr::Swap { from, to, to_network, len: len as u8, size: size as u8 })
        }
        b"immediate" => {
            let [_, to, value, ..] = parts(0b11)?;
            if number(to)? == 0 {
                return Ok(Expr::Verdict(Verdict::read(value.ok_or(EINVAL)?, scope.names)?));
            }
            let value = Value::read(value)?;
            Ok(Expr::Set { to: scope.writes(to, value.len.into())?, value })
        }
        b"lookup" => {
            let [_, set, from, to, id, flags, ..] = parts(0b11111)?;
            let set = scope.names.set(set.ok_or(EINVAL)?.text(NAME)?, id.map(|id| id.u32()).transpose()?)?;
            let inverted = match or_none(flags)? {
                0 => false,
                INVERTED => true,
                _ => return Err(EINVAL.into()),
            };
            // A map's verdict goes to register 0, and there is no other map.
            let map = to.is_some();
            if map && (number(to)? != 0 || !set.map || inverted) {
                return Err(EINVAL.into());
            }
            Ok(Expr::Lookup { set: set.place, from: scope.reads(from, set.key)?, map, inverted })
        }
        b"counter" => {
            let [_, bytes, packets, ..] = parts(0b111)?;
            let start = |part: Option<Attribute>| part.map_or(Ok(0), |part| part.u64()).map(AtomicU64::new);
            Ok(Expr::Counter { packets: start(packets)?, bytes: start(bytes)? })
        }
        b"limit" => {
            let [_, rate, unit, burst, kind, flags, ..] = parts(0b111111)?;
            let bytes = match or_none(kind)? {
                0 => false,
                1 => true,
                _ => return Err(EOPNOTSUPP.into()),
            };
            if or_none(flags)? & !INVERTED != 0 {
                return Err(EOPNOTSUPP.into());
            }
            let (rate, unit) = (rate.ok_or(EINVAL)?.u64()?, unit.ok_or(EINVAL)?.u64()?);
            let limit = Limit::new(rate, unit, or_none(burst)?, bytes, or_none(flags)? & INVERTED != 0)?;
            Ok(Expr::Limit(Box::try_new(limit).map_err(|_| ENOMEM)?))
        }
        b"log" => {
            let [_, group, prefix, snap, threshold, level, flags, ..] = parts(0b111111)?;
            // Logging to a program is a module of its own on Linux.
            if group.is_some() {
                return Err(if level.is_some() || flags.is_some() { EINVAL } else { ENOENT }.into());
            }
            // These two are of that alone.
            if snap.is_some() || threshold.is_some() {
                return Err(EOPNOTSUPP.into());
            }
            let level = level.map_or(Ok(LOG_WARNING), |level| level.u32())?;
            if level == 8 {
                return Err(EOPNOTSUPP.into());
            }
            let flags = or_none(flags)?;
            if level > 8 || flags & !LOG_FLAGS != 0 {
                return Err(EINVAL.into());
            }
            let prefix = copied(prefix.map_or(Ok(&[][..]), |prefix| prefix.text(LOG_PREFIX))?)?;
            let log = Log { prefix, level: level as u8, flags };
            Ok(Expr::Log(Box::try_new(log).map_err(|_| ENOMEM)?))
        }
        b"reject" => {
            let [_, kind, code, ..] = parts(0b11)?;
            let code = || code.ok_or(EINVAL)?.u8();
            Ok(Expr::Reject(match number(kind)? {
                0 => Reject::Unreachable(code()?),
                1 => Reject::Reset,
                2 => Reject::Either(Some(code()?).filter(|code| *code < 4).ok_or(EINVAL)?),
                _ => return Err(EINVAL.into()),
            }))
        }
        b"nat" => {
            let [_, kind, family, addr, last_addr, port, last_port, flags, ..] = parts(0b1111111)?;
            let what = match number(kind)? {
                0 => Translates::Source,
                1 => Translates::Destination,
                _ => return Err(EINVAL.into()),
            };
            let family = number(family)?;
            // An address of either version has no length.
            let len = match (family, addr) {
                (2, _) => 4,
                (10, _) => 16,
                (1, None) => 0,
                _ => return Err(EINVAL.into()),
            };
            let nat = Nat { what, family: family as u8, addrs: scope.pair(addr, last_addr, len)?, ports: None, flags: 0 };
            read_nat(nat, scope, (port, last_port), flags)
        }
        b"masq" | b"redir" => {
            let [_, first, second, third, ..] = parts(0b111)?;
            let masquerades = name == b"masq";
            let what = if masquerades { Translates::Masquerade } else { Translates::Redirect };
            let (flags, ports) = if masquerades { (first, (second, third)) } else { (third, (first, second)) };
            read_nat(Nat { what, family: 1, addrs: None, ports: None, flags: 0 }, scope, ports, flags)
        }
        _ => Err(ENOENT.into()),
    }
}

/// The ports and the flags of a translation.
fn read_nat(
    nat: Nat,
    scope: &Scope,
    (port, last_port): (Option<Attribute>, Option<Attribute>),
    flags: Option<Attribute>,
) -> Result<Expr, Fault> {
    let ports = scope.pair(port, last_port, 2)?;
    let flags = or_none(flags)?;
    // A network to a network, and an offset in a range of ports.
    if flags & !(NAT_ADDRESSES | NAT_PORTS | NAT_ANY_PORT | NAT_PERSISTENT) != 0 {
        return Err(EOPNOTSUPP.into());
    }
    let told = if nat.addrs.is_some() { NAT_ADDRESSES } else { 0 } | if ports.is_some() { NAT_PORTS } else { 0 };
    Ok(Expr::Nat(Nat { ports, flags: flags | told, ..nat }))
}

impl Expr {
    /// The most bytes of `base` that it reads, besides those that say where the
    /// headers are and end.
    pub fn reach(&self, wanted: Base) -> usize {
        match self {
            Self::Payload { base, offset, len, .. } if *base == wanted => *offset as usize + usize::from(*len),
            // A TCP header, for one, without its options.
            Self::Ct { .. } | Self::Log(_) | Self::Reject(_) => 20,
            _ => 0,
        }
    }

    /// Which of the things it does that not every chain can.
    pub fn needs(&self) -> u8 {
        match self {
            Self::Reject(_) => REJECTS,
            Self::Nat(nat) => match nat.what {
                Translates::Masquerade => MASQUERADES,
                Translates::Source => DISGUISES,
                Translates::Destination | Translates::Redirect => REDIRECTS,
            },
            _ => 0,
        }
    }

    /// Whether it asks for what is not in the packet, and not cheap to have: an
    /// interface's name, and whom the packet was for.
    pub fn asks(&self) -> bool {
        matches!(self, Self::Meta { key: Meta::InputName | Meta::OutputName | Meta::PacketType, .. } | Self::Log(_))
    }

    /// Write it as an attribute of a list. With `resets` a counter begins again.
    pub fn write(&self, out: &mut Writer, names: &dyn Written, resets: bool) {
        let element = out.nest(LIST_ELEM);
        let name: &[u8] = match self {
            Self::Meta { .. } => b"meta",
            Self::Ct { .. } => b"ct",
            Self::Payload { .. } => b"payload",
            Self::Cmp { .. } => b"cmp",
            Self::Range { .. } => b"range",
            Self::Mask { .. } => b"bitwise",
            Self::Swap { .. } => b"byteorder",
            Self::Set { .. } | Self::Verdict(_) => b"immediate",
            Self::Lookup { .. } => b"lookup",
            Self::Counter { .. } => b"counter",
            Self::Limit(_) => b"limit",
            Self::Log(_) => b"log",
            Self::Reject(_) => b"reject",
            Self::Nat(Nat { what: Translates::Masquerade, .. }) => b"masq",
            Self::Nat(Nat { what: Translates::Redirect, .. }) => b"redir",
            Self::Nat(_) => b"nat",
        };
        out.text(EXPR_NAME as u16, name);
        let data = out.nest(EXPR_DATA as u16);
        match self {
            Self::Meta { key, to } => {
                out.u32(2, *key as u32);
                out.u32(1, to.number());
            }
            Self::Ct { key, to } => {
                out.u32(1, to.number());
                out.u32(2, *key as u32);
            }
            Self::Payload { base, offset, len, to } => {
                out.u32(1, to.number());
                out.u32(2, *base as u32);
                out.u32(3, *offset);
                out.u32(4, (*len).into());
            }
            Self::Cmp { op, from, value } => {
                out.u32(1, from.number());
                out.u32(2, *op as u32);
                value.write(out, 3);
            }
            Self::Range { outside, from, low, high } => {
                out.u32(1, from.number());
                out.u32(2, (*outside).into());
                low.write(out, 3);
                high.write(out, 4);
            }
            Self::Mask { from, to, and, xor } => {
                out.u32(1, from.number());
                out.u32(2, to.number());
                out.u32(3, and.len.into());
                out.u32(6, 0);
                and.write(out, 4);
                xor.write(out, 5);
            }
            Self::Swap { from, to, to_network, len, size } => {
                out.u32(1, from.number());
                out.u32(2, to.number());
                out.u32(3, (*to_network).into());
                out.u32(4, (*len).into());
                out.u32(5, (*size).into());
            }
            Self::Set { to, value } => {
                out.u32(1, to.number());
                value.write(out, 2);
            }
            Self::Verdict(verdict) => {
                out.u32(1, 0);
                verdict.write(out, 2, names);
            }
            Self::Lookup { set, from, map, inverted } => {
                out.text(1, names.set_name(*set));
                out.u32(2, from.number());
                if *map {
                    out.u32(3, 0);
                }
                out.u32(5, (*inverted).into());
            }
            Self::Counter { packets, bytes } => {
                let take = |count: &AtomicU64| {
                    if resets { count.swap(0, Ordering::Relaxed) } else { count.load(Ordering::Relaxed) }
                };
                out.u64(1, take(bytes));
                out.u64(2, take(packets));
            }
            Self::Limit(limit) => {
                out.u64(1, limit.rate);
                out.u64(2, limit.unit);
                out.u32(3, limit.burst);
                out.u32(4, limit.bytes.into());
                out.u32(5, limit.over.into());
            }
            Self::Log(log) => {
                if !log.prefix.is_empty() {
                    out.text(2, &log.prefix);
                }
                out.u32(5, log.level.into());
                if log.flags != 0 {
                    out.u32(6, log.flags);
                }
            }
            Self::Reject(reject) => {
                let (kind, code) = match reject {
                    Reject::Unreachable(code) => (0, Some(code)),
                    Reject::Reset => (1, None),
                    Reject::Either(code) => (2, Some(code)),
                };
                out.u32(1, kind);
                if let Some(code) = code {
                    out.attribute(2, &[*code]);
                }
            }
            Self::Nat(nat) => {
                let mut range = |at: u16, pair: Option<(Reg, Reg)>| {
                    if let Some((first, last)) = pair {
                        out.u32(at, first.number());
                        out.u32(at + 1, last.number());
                    }
                };
                match nat.what {
                    Translates::Masquerade => {
                        range(2, nat.ports);
                        if nat.flags != 0 {
                            out.u32(1, nat.flags);
                        }
                    }
                    Translates::Redirect => {
                        range(1, nat.ports);
                        if nat.flags != 0 {
                            out.u32(3, nat.flags);
                        }
                    }
                    Translates::Source | Translates::Destination => {
                        range(3, nat.addrs);
                        range(5, nat.ports);
                        out.u32(1, (nat.what == Translates::Destination).into());
                        out.u32(2, nat.family.into());
                        if nat.flags != 0 {
                            out.u32(7, nat.flags);
                        }
                    }
                }
            }
        }
        out.end(data);
        out.end(element);
    }
}
