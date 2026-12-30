//! nftables' messages: batches that change the ruleset whole or not at all, and
//! lists of what is there.
//!
//! The messages and their numbers are those of the published netlink
//! specification of nftables (docs.kernel.org). What answers what is as Linux
//! answers Debian's nft 1.1.3 and messages made by hand.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::ControlFlow;

use super::expr::NAME;
use super::ruleset::{Act, Audience, Chain, Change, Draft, Kind, Rule, Ruleset, Table};
use super::set::{self, Element, Set};
use super::wire::{Attribute, Attributes, Fault, Writer, FAMILY_HEADER, HEADER};
use crate::syscall::errno::{EINVAL, ENOBUFS, ENOENT, ENOMEM, EOPNOTSUPP, EPERM, ERESTART};

/// nftables' number among the subsystems of nfnetlink. The first byte of a
/// message's kind says its kind, and the second its subsystem.
const SUBSYSTEM: u8 = 10;
const BATCH_BEGIN: u16 = 16;
const BATCH_END: u16 = 17;
/// The attribute of BATCH_BEGIN with the generation that it is for.
const BATCH_GENERATION: usize = 1;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;

// Flags of a message (netlink(7)).
const REQUEST: u16 = 1;
const MULTI: u16 = 2;
const ACK: u16 = 4;
const ECHO: u16 = 8;
const REPLACE: u16 = 0x100;
const CREATE: u16 = 0x400;
const APPEND: u16 = 0x800;
const DUMP: u16 = 0x300;
/// An error has the request's header alone, and says where the fault is.
const CAPPED: u16 = 0x100;
const ACK_TLVS: u16 = 0x200;
/// The attribute of an error with the place of the fault.
const FAULT_AT: u16 = 2;

// The kinds that ask.
const GET_TABLE: u8 = 1;
const GET_CHAIN: u8 = 4;
const GET_RULE: u8 = 7;
const GET_SET: u8 = 10;
const NEW_ELEMENTS: u8 = 12;
const GET_ELEMENTS: u8 = 13;
const NEW_GENERATION: u8 = 15;
const GET_GENERATION: u8 = 16;
const GET_OBJECT: u8 = 19;
const RESET_OBJECT: u8 = 21;
const GET_FLOWTABLE: u8 = 23;
const RESET_RULE: u8 = 25;
const RESET_ELEMENTS: u8 = 33;

/// The most bytes of one datagram, unless a message is longer.
const DATAGRAM: usize = 16 << 10;
/// The most bytes told of one batch.
const MOST_TOLD: usize = 4 << 20;

/// The change that a message's kind asks for.
fn change(kind: u8) -> Option<(Kind, Act)> {
    Some(match kind {
        0 => (Kind::Table, Act::New),
        2 => (Kind::Table, Act::Delete),
        3 => (Kind::Chain, Act::New),
        5 => (Kind::Chain, Act::Delete),
        6 => (Kind::Rule, Act::New),
        8 => (Kind::Rule, Act::Delete),
        9 => (Kind::Set, Act::New),
        11 => (Kind::Set, Act::Delete),
        12 => (Kind::Elements, Act::New),
        14 => (Kind::Elements, Act::Delete),
        26 => (Kind::Table, Act::Destroy),
        27 => (Kind::Chain, Act::Destroy),
        28 => (Kind::Rule, Act::Destroy),
        29 => (Kind::Set, Act::Destroy),
        30 => (Kind::Elements, Act::Destroy),
        _ => return None,
    })
}

/// Who asks.
pub struct Asker {
    /// Its socket's address.
    pub port: u32,
    /// Its process and that one's name.
    pub pid: u32,
    pub name: [u8; 16],
    /// Its socket's options: a refusal quotes no more than the request's header,
    /// and says where its fault is.
    pub cap_ack: bool,
    pub ext_ack: bool,
    /// It may change the machine's network.
    pub may: bool,
    /// It has not read all of the list before.
    pub busy: bool,
}

/// Where the ruleset is.
pub trait Holder {
    fn current(&self) -> Arc<Ruleset>;
    /// Put another in its place, all at once.
    fn put(&self, next: Ruleset) -> Result<(), i32>;
    /// Milliseconds that only go up.
    fn now(&self) -> u64;
    /// Whether a change is told to anyone.
    fn is_heard(&self) -> bool;
}

/// What comes of a datagram.
#[derive(Default)]
pub struct Reply {
    /// Datagrams to the one who asked.
    pub answers: Vec<Vec<u8>>,
    /// A list to follow them.
    pub dump: Option<Dump>,
    /// Datagrams to those who listen, or an error when they are lost.
    pub told: Option<Result<Vec<Vec<u8>>, i32>>,
}

/// One message.
#[derive(Clone, Copy)]
struct Message<'a> {
    kind: u16,
    flags: u16,
    sequence: u32,
    whole: &'a [u8],
}

impl Message<'_> {
    fn subsystem(&self) -> u8 {
        (self.kind >> 8) as u8
    }

    fn family(&self) -> u8 {
        self.whole.get(HEADER).copied().unwrap_or(0)
    }
}

/// The messages in `data`. One with a length that cannot be ends them.
fn messages(data: &[u8]) -> impl Iterator<Item = Message<'_>> {
    let mut rest = data;
    core::iter::from_fn(move || {
        let header = rest.first_chunk::<HEADER>()?;
        let word = |at: usize| u32::from_ne_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let whole = rest.get(..word(0) as usize).filter(|whole| whole.len() >= HEADER)?;
        let kind = u16::from_ne_bytes([header[4], header[5]]);
        let flags = u16::from_ne_bytes([header[6], header[7]]);
        rest = rest.get(whole.len().next_multiple_of(4)..).unwrap_or(&[]);
        Some(Message { kind, flags, sequence: word(8), whole })
    })
    .filter(|message| message.flags & REQUEST != 0 && message.kind >= BATCH_BEGIN)
}

/// Datagrams with whole messages in them.
#[derive(Default)]
struct Datagrams {
    ready: Vec<Vec<u8>>,
    open: Writer,
    failed: bool,
}

impl Datagrams {
    /// Write a message, in a new datagram when the last one is full.
    fn add(&mut self, write: impl FnOnce(&mut Writer)) {
        if self.open.len() >= DATAGRAM / 2 {
            self.close();
        }
        write(&mut self.open);
    }

    fn close(&mut self) {
        match core::mem::take(&mut self.open).finish() {
            Ok(bytes) if bytes.is_empty() => {}
            Ok(bytes) if self.ready.try_reserve(1).is_ok() => self.ready.push(bytes),
            _ => self.failed = true,
        }
    }

    fn finish(mut self) -> Result<Vec<Vec<u8>>, i32> {
        self.close();
        if self.failed { Err(ENOBUFS) } else { Ok(self.ready) }
    }
}

/// Write what became of a request. A fault has a datagram of its own: nft reads
/// no further in the one that brings it one.
fn acknowledge(out: &mut Datagrams, asker: &Asker, request: &Message, fault: Fault) {
    if fault.errno != 0 {
        out.close();
    }
    let capped = fault.errno == 0 || asker.cap_ack;
    let placed = asker.ext_ack && fault.at != 0;
    let flags = if capped { CAPPED } else { 0 } | if placed { ACK_TLVS } else { 0 };
    out.add(|out| {
        let message = out.message(NLMSG_ERROR, flags, request.sequence, asker.port);
        out.put(&(-fault.errno).to_ne_bytes());
        let quoted = if capped { &request.whole[..HEADER] } else { request.whole };
        out.put(quoted);
        out.put(&[0; 3][..quoted.len().next_multiple_of(4) - quoted.len()]);
        if placed {
            out.attribute(FAULT_AT, &fault.at.to_ne_bytes());
        }
        out.close(message);
    });
    if fault.errno != 0 {
        out.close();
    }
}

/// Carry out the messages in `data`. The caller sees to it that only one is at
/// work at a time.
pub fn answer(data: &[u8], asker: &Asker, holder: &dyn Holder) -> Result<Reply, i32> {
    let mut reply = Reply::default();
    let mut out = Datagrams::default();
    let mut messages = messages(data);
    while let Some(message) = messages.next() {
        if !asker.may {
            acknowledge(&mut out, asker, &message, EPERM.into());
            break;
        }
        if message.kind == BATCH_BEGIN {
            reply.told = batch(&message, &mut messages, &mut out, asker, holder);
            // A batch is all of its datagram.
            break;
        }
        match ask(&message, &mut out, asker, holder, &mut reply.dump) {
            Ok(()) if message.flags & ACK == 0 || reply.dump.is_some() => {}
            Ok(()) => acknowledge(&mut out, asker, &message, 0.into()),
            Err(fault) => acknowledge(&mut out, asker, &message, fault),
        }
    }
    reply.answers = out.finish()?;
    Ok(reply)
}

/// The changes of a batch, written for those who are told.
struct Told {
    /// None when nobody hears.
    out: Option<Datagrams>,
    /// There is one.
    any: bool,
    len: usize,
    /// With the flags of the request at work.
    to: Header,
    rules: Vec<ToldRule>,
}

/// Where the message about a new rule is. Its last attribute is for the rule
/// before it, which shows when the batch is over.
struct ToldRule {
    datagram: usize,
    message: usize,
    len: usize,
    /// The handles of its table and its own.
    of: (u64, u64),
}

/// The bytes of an attribute with a handle.
const PLACE: usize = 12;

impl Told {
    /// The rule before each rule. As from Linux there is none for the last of a
    /// chain.
    fn places(&self, next: &Ruleset) -> Result<Vec<Option<u64>>, i32> {
        let mut known = Vec::new();
        for table in next.tables.iter().filter(|_| !self.rules.is_empty()) {
            for chain in table.chains.iter().filter_map(|&place| next.chain(place)) {
                known.try_reserve(chain.rules.len()).map_err(|_| ENOMEM)?;
                known.extend(chain.rules.windows(3).map(|rules| ((table.handle, rules[1].handle), rules[0].handle)));
            }
        }
        known.sort_unstable();
        let mut places = Vec::new();
        places.try_reserve_exact(self.rules.len()).map_err(|_| ENOMEM)?;
        places.extend(self.rules.iter().map(|rule| {
            let at = known.binary_search_by_key(&rule.of, |(of, _)| *of).ok()?;
            Some(known[at].1)
        }));
        Ok(places)
    }

    /// Write the places into the messages, or take the attribute out.
    fn settle(rules: &[ToldRule], places: &[Option<u64>], datagrams: &mut [Vec<u8>]) {
        // The last first, so that the others stay where they are.
        for (rule, place) in rules.iter().zip(places).rev() {
            let Some(bytes) = datagrams.get_mut(rule.datagram) else { continue };
            let end = rule.message + rule.len;
            if bytes.len() < end {
                continue;
            }
            if let Some(place) = place {
                bytes[end - 8..end].copy_from_slice(&place.to_be_bytes());
            } else {
                bytes.drain(end - PLACE..end);
                bytes[rule.message..rule.message + 4].copy_from_slice(&((rule.len - PLACE) as u32).to_ne_bytes());
            }
        }
    }
}

impl Audience for Told {
    fn told(&mut self, gone: bool, change: &Change, names: &Ruleset) {
        self.any = true;
        let Some(out) = &mut self.out else { return };
        if self.len > MOST_TOLD {
            out.failed = true;
            return;
        }
        let to = self.to;
        let mut message = 0;
        let mut len = 0;
        out.add(|out| {
            message = out.len();
            describe(out, to, gone, change, names, false);
            len = out.len() - message;
        });
        self.len += len;
        if let (Change::Rule(table, chain, index), false) = (change, gone) {
            if self.rules.try_reserve(1).is_err() {
                out.failed = true;
                return;
            }
            let of = (table.handle, chain.rules.get(*index).map_or(0, |rule| rule.handle));
            self.rules.push(ToldRule { datagram: out.ready.len(), message, len, of });
        }
    }
}

fn batch<'a>(
    begin: &Message,
    messages: &mut dyn Iterator<Item = Message<'a>>,
    out: &mut Datagrams,
    asker: &Asker,
    holder: &dyn Holder,
) -> Option<Result<Vec<Vec<u8>>, i32>> {
    let (current, now) = (holder.current(), holder.now());
    let draft = begins(begin, &current).and_then(|()| Ok(Draft::new(&current, now)?));
    let mut draft = match draft {
        Ok(draft) => draft,
        Err(fault) => {
            acknowledge(out, asker, begin, fault);
            return None;
        }
    };
    let generation = current.next_generation();
    drop(current);
    let mut told = Told {
        out: None,
        any: false,
        len: 0,
        to: Header { flags: 0, sequence: begin.sequence, port: asker.port, generation, now },
        rules: Vec::new(),
    };
    let heard = holder.is_heard();
    let (mut first, mut last) = (None, None);
    let (mut whole, mut failed, mut echo) = (false, false, false);
    // The messages by their numbers in the draft, for a fault that shows at the
    // end.
    let mut applied: Vec<Message> = Vec::new();
    for message in messages {
        if message.kind == BATCH_END {
            (whole, last) = (true, Some(message));
            break;
        }
        first.get_or_insert(message.sequence);
        if message.flags & ECHO != 0 || heard {
            echo |= message.flags & ECHO != 0;
            told.out.get_or_insert_default();
        }
        (told.to.sequence, told.to.flags) = (message.sequence, message.flags);
        let result = match change(message.kind as u8).filter(|_| message.subsystem() == SUBSYSTEM) {
            _ if applied.try_reserve(1).is_err() => Err(ENOMEM.into()),
            Some(what) => {
                applied.push(message);
                draft.apply(what, message.flags, message.family(), message.whole, &mut told)
            }
            None => other(&message),
        };
        match result {
            Ok(()) if message.flags & ACK == 0 => {}
            Ok(()) => acknowledge(out, asker, &message, 0.into()),
            Err(fault) => {
                failed = true;
                acknowledge(out, asker, &message, fault);
            }
        }
    }
    if failed {
        return None;
    }
    let next = match draft.finish() {
        Ok(next) => next,
        Err((number, fault)) => {
            let at = applied.get((number as usize).wrapping_sub(1)).unwrap_or(begin);
            acknowledge(out, asker, at, fault);
            return None;
        }
    };
    // nft checks a file with a batch that has no end.
    if !whole {
        return None;
    }
    let places = told.places(&next);
    // What is there already is no new generation.
    let put = if told.any { holder.put(next) } else { Ok(()) };
    if let Err(errno) = put {
        acknowledge(out, asker, begin, errno.into());
        return None;
    }
    if let Some(end) = last.filter(|end| end.flags & ACK != 0) {
        acknowledge(out, asker, &end, 0.into());
    }
    let mut events = told.out.filter(|_| told.any)?;
    events.close();
    let to = Header { flags: 0, sequence: first.unwrap_or(begin.sequence), ..told.to };
    events.add(|out| write_generation(out, to, asker));
    let events = events.finish().and_then(|mut events| {
        Told::settle(&told.rules, &places?, &mut events);
        Ok(events)
    });
    if echo {
        // Without memory for them the asker's are lost, and it is told so.
        match &events {
            Ok(events) => {
                for event in events {
                    out.close();
                    out.add(|out| out.put(event));
                }
            }
            Err(_) => out.failed = true,
        }
    }
    heard.then_some(events)
}

/// Whether a batch may begin.
fn begins(begin: &Message, current: &Ruleset) -> Result<(), Fault> {
    let attributes = Attributes::of(begin.whole)?;
    // The subsystem is in the header's last two bytes, in network order.
    if begin.whole[HEADER + 2..HEADER + FAMILY_HEADER] != [0, SUBSYSTEM] {
        return Err(EOPNOTSUPP.into());
    }
    let [_, generation] = attributes.table::<2>(1 << BATCH_GENERATION)?;
    match generation {
        Some(generation) if generation.u32()? != current.generation => Err(ERESTART.into()),
        _ => Ok(()),
    }
}

/// A message in a batch that is about nothing that is here: objects and flow
/// tables cannot be made, as on a Linux without the module of their kind.
fn other(message: &Message) -> Result<(), Fault> {
    const NEW_OBJECT: u8 = 18;
    const DELETE_OBJECT: u8 = 20;
    const NEW_FLOWTABLE: u8 = 22;
    const DELETE_FLOWTABLE: u8 = 24;
    const DESTROY_OBJECT: u8 = 31;
    const DESTROY_FLOWTABLE: u8 = 32;
    if message.subsystem() != SUBSYSTEM {
        return Err(EINVAL.into());
    }
    match message.kind as u8 {
        NEW_OBJECT | NEW_FLOWTABLE | DELETE_OBJECT | DELETE_FLOWTABLE => Err(ENOENT.into()),
        DESTROY_OBJECT | DESTROY_FLOWTABLE => Ok(()),
        _ => Err(EINVAL.into()),
    }
}

/// Answer a message that changes nothing.
fn ask(
    message: &Message,
    out: &mut Datagrams,
    asker: &Asker,
    holder: &dyn Holder,
    dump: &mut Option<Dump>,
) -> Result<(), Fault> {
    if message.subsystem() != SUBSYSTEM {
        return Err(EINVAL.into());
    }
    let attributes = Attributes::of(message.whole)?;
    let (kind, family) = (message.kind as u8, message.family());
    let rules = holder.current();
    let (now, generation) = (holder.now(), rules.generation);
    let to = Header { flags: 0, sequence: message.sequence, port: asker.port, generation, now };
    let resets = matches!(kind, RESET_RULE | RESET_ELEMENTS);
    if message.flags & DUMP != 0 && kind != GET_GENERATION {
        // Linux has one list at a time too.
        if asker.busy || dump.is_some() {
            return Err(crate::syscall::errno::EBUSY.into());
        }
        // Of what a list is asked by, the rest leaves out nothing.
        let [_, table, name, ..] = attributes.table::<32>(!0)?;
        let table = table.map(|table| table.text(NAME)).transpose()?;
        let mut list = Dump { what: What::Nothing, family, to, table: 0, item: 0, place: 0, ended: false, resets, rules };
        let rules = &list.rules;
        list.what = match kind {
            GET_TABLE => What::Tables,
            GET_CHAIN => What::Chains,
            GET_SET => What::Sets { of: table.map(super::wire::copied).transpose()? },
            GET_RULE | RESET_RULE => What::Rules {
                of: table.map(super::wire::copied).transpose()?,
                chain: name.map(|name| super::wire::copied(name.text(NAME)?).map_err(Fault::from)).transpose()?,
            },
            GET_ELEMENTS | RESET_ELEMENTS => {
                let (at, set) = find_set(rules, family, &attributes)?;
                What::Elements { table: at, set }
            }
            GET_OBJECT | RESET_OBJECT | GET_FLOWTABLE => What::Nothing,
            _ => return Err(EINVAL.into()),
        };
        *dump = Some(list);
        return Ok(());
    }
    let table_of = |table: Option<Attribute>| {
        let name = table.ok_or(EINVAL)?;
        rules.table(family, name.text(NAME)?).map(|at| &*rules.tables[at]).ok_or(name.fault(ENOENT))
    };
    match kind {
        GET_GENERATION => out.add(|out| write_generation(out, to, asker)),
        GET_TABLE => {
            let [_, name] = attributes.table::<2>(0b10)?;
            let table = table_of(name)?;
            out.add(|out| describe(out, to, false, &Change::Table(table), &rules, false));
        }
        GET_CHAIN => {
            let [_, table, _, name] = attributes.table::<4>(0b1010)?;
            let table = table_of(table)?;
            let name = name.ok_or(EINVAL)?;
            let chain = rules.chain_in(table, name.text(NAME)?).and_then(|at| rules.chain(at)).ok_or(name.fault(ENOENT))?;
            out.add(|out| describe(out, to, false, &Change::Chain(table, chain), &rules, false));
        }
        GET_RULE | RESET_RULE => {
            let [_, table, name, handle] = attributes.table::<4>(0b1110)?;
            let table = table_of(table)?;
            let (name, handle) = (name.ok_or(EINVAL)?, handle.ok_or(EINVAL)?);
            let chain = rules.chain_in(table, name.text(NAME)?).and_then(|at| rules.chain(at)).ok_or(name.fault(ENOENT))?;
            let number = handle.u64()?;
            let index = chain.rules.iter().position(|rule| rule.handle == number).ok_or(handle.fault(ENOENT))?;
            out.add(|out| describe(out, to, false, &Change::Rule(table, chain, index), &rules, resets));
        }
        GET_SET => {
            let (at, place) = find_set(&rules, family, &attributes)?;
            let set = rules.set(place).ok_or(ENOENT)?;
            out.add(|out| describe(out, to, false, &Change::Set(&rules.tables[at], set), &rules, false));
        }
        GET_ELEMENTS | RESET_ELEMENTS => {
            let (at, place) = find_set(&rules, family, &attributes)?;
            let set = rules.set(place).ok_or(ENOENT)?;
            let [_, _, _, list] = attributes.table::<4>(0b1110)?;
            for attribute in list.ok_or(EINVAL)?.nested().each() {
                let attribute = attribute?;
                let (key, element) = element_of(set, &attribute, now).map_err(|fault| attribute.fault(fault.errno))?;
                let change = Change::Element(&rules.tables[at], set, key, element);
                out.add(|out| describe(out, to, false, &change, &rules, false));
            }
        }
        _ => return Err(EINVAL.into()),
    }
    Ok(())
}

/// The table and the set that attributes name.
fn find_set(rules: &Ruleset, family: u8, attributes: &Attributes) -> Result<(usize, u32), Fault> {
    let [_, table, name, _] = attributes.table::<4>(0b1110)?;
    let (table, name) = (table.ok_or(EINVAL)?, name.ok_or(EINVAL)?);
    let at = rules.table(family, table.text(NAME)?).ok_or(table.fault(ENOENT))?;
    let place = rules.set_in(&rules.tables[at], name.text(NAME)?).ok_or(name.fault(ENOENT))?;
    Ok((at, place))
}

/// The element that `attribute` asks for.
fn element_of<'a>(set: &'a Set, attribute: &Attribute, now: u64) -> Result<(&'a [u8], &'a Element), Fault> {
    let [_, key, _, flags] = attribute.nested().table::<4>(0b1010)?;
    let flags = flags.map_or(Ok(0), |flags| flags.u32())?;
    if flags & set::EVERY != 0 {
        return Ok((&[], set.every(now).ok_or(ENOENT)?));
    }
    let key = Draft::key(set, key.ok_or(EINVAL)?)?;
    let at = set.get(&key[..set.key_len], flags & set::END != 0, now).ok_or(ENOENT)?;
    Ok(set.element(at, now).ok_or(ENOENT)?)
}

/// What a message to a program says of itself.
#[derive(Clone, Copy)]
struct Header {
    flags: u16,
    sequence: u32,
    port: u32,
    generation: u32,
    /// Milliseconds, for which elements are there and how long they stay. A list has
    /// them all as they were when it was asked for.
    now: u64,
}

impl Header {
    fn begin(self, out: &mut Writer, kind: u8, flags: u16, family: u8) -> super::wire::Open {
        let kind = u16::from(SUBSYSTEM) << 8 | u16::from(kind);
        let open = out.message(kind, self.flags | flags, self.sequence, self.port);
        let [high, low] = (self.generation as u16).to_be_bytes();
        out.put(&[family, 0, high, low]);
        open
    }
}

fn write_generation(out: &mut Writer, to: Header, asker: &Asker) {
    let message = to.begin(out, NEW_GENERATION, 0, 0);
    out.u32(1, to.generation);
    out.u32(2, asker.pid);
    out.text(3, asker.name.split(|&byte| byte == 0).next().unwrap_or(&[]));
    out.close(message);
}

/// Write the message about one thing, there or gone. With `resets` its counters
/// begin again.
fn describe(out: &mut Writer, to: Header, gone: bool, change: &Change, names: &Ruleset, resets: bool) {
    let listed = to.flags & MULTI != 0;
    let asked = to.flags;
    let to = Header { flags: asked & MULTI, ..to };
    let made = if gone || listed { 0 } else { CREATE };
    let kind = |new: u8| if gone { new + 2 } else { new };
    match change {
        Change::Table(table) => {
            let message = to.begin(out, kind(0), 0, table.family);
            out.text(1, &table.name);
            out.u32(2, table.flags);
            out.u64(4, table.handle);
            words(out, 6, &table.userdata);
            out.close(message);
        }
        Change::Chain(table, chain) => {
            let message = to.begin(out, kind(3), made, table.family);
            out.text(1, &table.name);
            out.u64(2, chain.handle);
            out.text(3, &chain.name);
            // As from Linux, of what is gone there is no more than its name.
            if gone {
                out.close(message);
                return;
            }
            if let Some(start) = &chain.start {
                let hook = out.nest(4);
                out.u32(1, start.hook as u32);
                out.u32(2, start.priority as u32);
                out.end(hook);
                out.u32(5, (!start.drops).into());
                out.text(7, if start.nat { b"nat" } else { b"filter" });
                out.u32(10, 1);
            }
            words(out, 12, &chain.userdata);
            out.close(message);
        }
        Change::Rule(table, chain, index) => {
            let Some(rule) = chain.rules.get(*index) else { return };
            let flags = match gone {
                true => 0,
                false if listed => APPEND,
                false if asked & REPLACE != 0 => APPEND,
                false => asked & (CREATE | APPEND),
            };
            let message = to.begin(out, kind(6), flags, table.family);
            let before = index.checked_sub(1).filter(|_| listed).and_then(|at| chain.rules.get(at));
            write_rule(out, table, chain, before, rule, names, resets);
            if !gone && !listed {
                out.u64(6, 0);
            }
            out.close(message);
        }
        Change::Set(table, set) => {
            let message = to.begin(out, kind(9), made, table.family);
            write_set(out, table, set, gone);
            out.close(message);
        }
        Change::Element(table, set, key, element) => {
            let message = to.begin(out, kind(NEW_ELEMENTS), made, table.family);
            out.text(1, &table.name);
            out.text(2, &set.name);
            let list = out.nest(3);
            write_element(out, set, key, element, names, to.now);
            out.end(list);
            out.close(message);
        }
    }
}

/// What a program keeps with a thing.
fn words(out: &mut Writer, kind: u16, userdata: &[u8]) {
    if !userdata.is_empty() {
        out.attribute(kind, userdata);
    }
}

fn write_rule(
    out: &mut Writer,
    table: &Table,
    chain: &Chain,
    before: Option<&Arc<Rule>>,
    rule: &Rule,
    names: &Ruleset,
    resets: bool,
) {
    out.text(1, &table.name);
    out.text(2, &chain.name);
    out.u64(3, rule.handle);
    if let Some(before) = before {
        out.u64(6, before.handle);
    }
    let list = out.nest(4);
    for expr in &rule.exprs {
        expr.write(out, names, resets);
    }
    out.end(list);
    words(out, 7, &rule.userdata);
}

fn write_set(out: &mut Writer, table: &Table, set: &Set, gone: bool) {
    out.text(1, &table.name);
    out.text(2, &set.name);
    out.u64(16, set.handle);
    if gone {
        return;
    }
    if set.flags != 0 {
        out.u32(3, set.flags);
    }
    out.u32(4, set.key_type);
    out.u32(5, set.key_len as u32);
    if set.is(set::MAP) {
        // A verdict and its chain, as long as Linux says.
        out.u32(6, set.data_type);
        out.u32(7, 16);
    }
    if set.timeout != 0 {
        out.u64(11, set.timeout);
    }
    if set.collect != 0 {
        out.u32(12, set.collect);
    }
    if let Some(policy) = set.policy {
        out.u32(8, policy);
    }
    words(out, 13, &set.userdata);
    let about = out.nest(9);
    if set.size != 0 {
        out.u32(1, set.size);
    }
    out.end(about);
}

/// One element, whose key is empty when it is for every other. `now` is in
/// milliseconds.
fn write_element(out: &mut Writer, set: &Set, key: &[u8], element: &Element, names: &Ruleset, now: u64) {
    let item = out.nest(super::expr::LIST_ELEM);
    if !key.is_empty() {
        super::expr::write_value(out, 1, key);
    }
    if let Some(verdict) = element.verdict {
        verdict.write(out, 2, names);
    }
    let flags = if element.end { set::END } else { 0 } | if key.is_empty() { set::EVERY } else { 0 };
    if flags != 0 {
        out.u32(3, flags);
    }
    if element.timeout != 0 {
        // The set says it of all others.
        if element.timeout != set.timeout {
            out.u64(4, element.timeout);
        }
        out.u64(5, element.expires.saturating_sub(now));
    }
    if let Some(userdata) = &element.userdata {
        out.attribute(6, userdata);
    }
    out.end(item);
}

/// What a list is of. A name leaves out what is in no such table or chain.
enum What {
    Tables,
    Chains,
    Sets { of: Option<Vec<u8>> },
    Rules { of: Option<Vec<u8>>, chain: Option<Vec<u8>> },
    Elements { table: usize, set: u32 },
    /// Of what this kernel does not have.
    Nothing,
}

/// A list on its way to a program, made as that reads it, of the ruleset that
/// was there when it asked.
pub struct Dump {
    rules: Arc<Ruleset>,
    what: What,
    /// 0 for all.
    family: u8,
    to: Header,
    /// What comes next: a table, one of its chains or sets, and one of the
    /// rules or elements of that.
    table: usize,
    item: usize,
    place: usize,
    ended: bool,
    resets: bool,
}

impl Dump {
    /// Whether all of it has been read.
    pub fn is_over(&self) -> bool {
        self.ended
    }

    /// Its next datagram, of `room` bytes or less unless one thing alone is
    /// longer.
    pub fn next(&mut self, room: usize) -> Result<Vec<u8>, i32> {
        let mut out = Writer::new();
        self.to.flags = MULTI;
        while !self.ended {
            let (len, before) = (out.len(), (self.table, self.item, self.place));
            let went = self.step(&mut out, room);
            if out.len() > room && len != 0 {
                out.cut(len);
                (self.table, self.item, self.place) = before;
                break;
            }
            if went.is_break() {
                if out.len() + HEADER + 4 > room && !out.is_empty() {
                    break;
                }
                let message = out.message(NLMSG_DONE, MULTI, self.to.sequence, self.to.port);
                out.put(&[0; 4]);
                out.close(message);
                self.ended = true;
            }
        }
        out.finish()
    }

    /// Write the next message, and go on to what is after it. Break at the end.
    fn step(&mut self, out: &mut Writer, room: usize) -> ControlFlow<()> {
        let (rules, now) = (&self.rules, self.to.now);
        if let What::Elements { table, set } = self.what {
            let Some(set) = rules.set(set).filter(|set| self.place <= set.len()) else {
                return ControlFlow::Break(());
            };
            let table = &rules.tables[table];
            let message = self.to.begin(out, NEW_ELEMENTS, 0, table.family);
            out.text(1, &table.name);
            out.text(2, &set.name);
            let list = out.nest(3);
            // An element is far below 1 KiB, and the first ones are few.
            let most = room.saturating_sub(1024).clamp(2048, DATAGRAM);
            while self.place < set.len() && out.len() < most {
                // From the last to the first, as Linux lists intervals.
                if let Some((key, element)) = set.element(set.len() - 1 - self.place, now) {
                    write_element(out, set, key, element, rules, now);
                }
                self.place += 1;
            }
            if self.place == set.len() && out.len() < most {
                if let Some(element) = set.every(now) {
                    write_element(out, set, &[], element, rules, now);
                }
                self.place += 1;
            }
            out.end(list);
            out.close(message);
            return ControlFlow::Continue(());
        }
        let Some(table) = rules.tables.get(self.table).filter(|_| !matches!(self.what, What::Nothing)) else {
            return ControlFlow::Break(());
        };
        let named = |of: &Option<Vec<u8>>| of.as_ref().is_none_or(|of| *of == table.name);
        let wanted = (self.family == 0 || self.family == table.family)
            && match &self.what {
                What::Sets { of } | What::Rules { of, .. } => named(of),
                _ => true,
            };
        let listed = match &self.what {
            _ if !wanted => None,
            What::Tables if self.item == 0 => Some((Some(Change::Table(table)), 1)),
            What::Chains => table.chains.get(self.item).map(|&at| (rules.chain(at).map(|chain| Change::Chain(table, chain)), 1)),
            What::Sets { .. } => table.sets.get(self.item).map(|&at| (rules.set(at).map(|set| Change::Set(table, set)), 1)),
            What::Rules { chain: only, .. } => table.chains.get(self.item).map(|&at| {
                let chain = rules.chain(at).filter(|chain| only.as_ref().is_none_or(|only| *only == chain.name));
                match chain.filter(|chain| self.place < chain.rules.len()) {
                    Some(chain) => (Some(Change::Rule(table, chain, self.place)), 0),
                    None => (None, 1),
                }
            }),
            _ => None,
        };
        match listed {
            Some((change, on)) => {
                if let Some(change) = change {
                    let before = out.len();
                    describe(out, self.to, false, &change, rules, false);
                    // Its counters begin again only when this one is sent.
                    if self.resets && (out.len() <= room || before == 0) {
                        out.cut(before);
                        describe(out, self.to, false, &change, rules, true);
                    }
                }
                (self.item, self.place) = if on == 0 { (self.item, self.place + 1) } else { (self.item + 1, 0) };
            }
            None => (self.table, self.item, self.place) = (self.table + 1, 0, 0),
        }
        ControlFlow::Continue(())
    }
}
