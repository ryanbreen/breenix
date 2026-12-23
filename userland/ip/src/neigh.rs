//! ip neighbour: ip-neighbour(8). Attribute numbers are those of the
//! kernel's published rt-neigh netlink specification.
use crate::args::*;
use crate::link::{hexadecimal, pad, Filter, Link};
use crate::names::Set;
use crate::out::{Json, Paint};
use crate::{usage, Ip};
use bu_netcfg::kernel::{word, Attrs, Message, Request, CREATE, DUMP, EXCLUSIVE, REPLACE};
use bu_netcfg::{invalid, Result};
use std::collections::BTreeSet;

pub const NEW: u16 = 28;
const DELETE: u16 = 29;
const GET: u16 = 30;
/// The size of struct ndmsg.
const HEADER: usize = 12;
pub const TO: u16 = 1;
pub const HARDWARE: u16 = 2;
const CACHE: u16 = 3;
const PROBES: u16 = 4;
const MASTER: u16 = 9;
const PROTOCOL: u16 = 12;
const MORE_FLAGS: u16 = 15;

const NOARP: u16 = 0x40;
const PERMANENT: u16 = 0x80;
const FAILED: u16 = 0x20;
const STATES: [(u16, &str); 8] = [
    (0x01, "INCOMPLETE"),
    (0x02, "REACHABLE"),
    (0x04, "STALE"),
    (0x08, "DELAY"),
    (0x10, "PROBE"),
    (FAILED, "FAILED"),
    (NOARP, "NOARP"),
    (PERMANENT, "PERMANENT"),
];
const USE: u8 = 0x01;
const PROXY: u8 = 0x08;
const LEARNED: u8 = 0x10;
const ROUTER: u8 = 0x80;
const MANAGED: u32 = 1;

struct Neighbour<'a> {
    index: u32,
    state: u16,
    flags: u8,
    attrs: Attrs<'a>,
}
impl<'a> Neighbour<'a> {
    fn parse(m: &'a Message) -> Result<Self> {
        let b = &m.body;
        if m.kind != NEW && m.kind != DELETE || b.len() < HEADER {
            return Err(invalid());
        }
        Ok(Self {
            index: word(b, 4).ok_or_else(invalid)?,
            state: u16::from_ne_bytes([b[8], b[9]]),
            flags: b[10],
            attrs: Attrs::parse(&b[HEADER..])?,
        })
    }
    fn to(&self) -> &'a [u8] {
        self.attrs.get(TO).unwrap_or_default()
    }
    /// Hundredths of a second since the entry was confirmed, used, and
    /// updated, and its users.
    fn cache(&self) -> Option<[u32; 4]> {
        let c = self.attrs.get(CACHE)?;
        Some([word(c, 0)?, word(c, 4)?, word(c, 8)?, word(c, 12)?])
    }
}
#[derive(Default)]
struct Wanted {
    to: Option<Prefix>,
    device: Option<u32>,
    master: Option<u32>,
    alone: bool,
    states: Option<u16>,
    unused: bool,
    proxy: bool,
    protocol: Option<u8>,
}
impl Wanted {
    fn passes(&self, n: &Neighbour) -> bool {
        // Without a choice of states, entries that need no resolution are
        // left out. A learned or proxied one is not in any state's list.
        let states = self.states.unwrap_or(0xff & !NOARP);
        self.device.is_none_or(|d| d == n.index)
            && (n.state & states != 0 || n.flags & (PROXY | LEARNED) != 0)
            && self.to.as_ref().is_none_or(|p| p.contains(n.to()))
            && !(self.unused && n.cache().is_some_and(|c| c[3] != 0))
            && self
                .protocol
                .is_none_or(|p| n.attrs.u8(PROTOCOL) == Some(p))
    }
}
fn state(word: &[u8]) -> Result<u16> {
    if word == b"none" {
        return Ok(0);
    }
    STATES
        .iter()
        .find(|s| s.1.as_bytes().eq_ignore_ascii_case(word))
        .map(|s| s.0)
        .or_else(|| Some(u8::try_from(number(word)?).ok()?.into()))
        .ok_or_else(|| wrong(word, "nud state is bad"))
}

impl Ip<'_> {
    pub fn neighbour(&mut self, mut words: Words) -> Result<()> {
        let command = words.next().unwrap_or(b"show");
        let is = |full: &str| !command.is_empty() && full.as_bytes().starts_with(command);
        if is("add") {
            self.neighbour_change(NEW, CREATE | EXCLUSIVE, words)
        } else if is("change") || command == b"chg" {
            self.neighbour_change(NEW, REPLACE, words)
        } else if is("replace") {
            self.neighbour_change(NEW, CREATE | REPLACE, words)
        } else if is("delete") {
            self.neighbour_change(DELETE, 0, words)
        } else if is("get") {
            self.neighbour_get(words)
        } else if is("show") || is("list") || matches!(command, b"lst" | b"ls") {
            self.neighbour_show(words)
        } else if is("flush") {
            self.neighbour_flush(words)
        } else if is("help") {
            Err(usage())
        } else {
            Err(unknown(command, "neigh"))
        }
    }
    fn neighbour_family(&self) -> u8 {
        match self.opt.family {
            f @ (INET | INET6) => f,
            _ => 0,
        }
    }
    fn neighbour_filter(&mut self, words: &mut Words) -> Result<Wanted> {
        let family = self.neighbour_family();
        let mut wanted = Wanted::default();
        while let Some(key) = words.next() {
            match key {
                b"dev" => wanted.device = Some(self.index(words.value()?)?),
                b"master" => wanted.master = Some(self.master(words)?),
                b"vrf" => return Err(wrong(words.value()?, "Not a valid VRF name\n")),
                b"nomaster" => wanted.alone = true,
                b"unused" => wanted.unused = true,
                b"proxy" => wanted.proxy = true,
                b"nud" => {
                    let word = words.value()?;
                    let bits = if word == b"all" { 0xff } else { state(word)? };
                    wanted.states = Some(wanted.states.unwrap_or(0) | bits)
                }
                b"protocol" => {
                    let word = words.value()?;
                    let n = self.byte(Set::Protocol, word, "invalid \"protocol\"\n")?;
                    wanted.protocol = Some(n).filter(|&n| n != 0)
                }
                b"help" => return Err(usage()),
                _ => {
                    let word = if key == b"to" { words.value()? } else { key };
                    wanted.to = Some(Prefix::parse(word, family)?)
                }
            }
        }
        Ok(wanted)
    }
    fn neighbours(&mut self, wanted: &Wanted) -> Result<Vec<Message>> {
        let list = if self.net.netlink() {
            self.learn()?;
            let mut header = [0; HEADER];
            header[0] = self.neighbour_family();
            header[10] = if wanted.proxy { PROXY } else { 0 };
            let mut r = Request::new(GET, DUMP, &header);
            if let Some(m) = wanted.master {
                r.u32(MASTER, m);
            }
            self.ask(r)?
        } else if self.opt.family == INET6 || wanted.proxy || wanted.master.is_some() {
            // The ARP table holds IPv4 neighbours alone, with no proxies, and
            // a kernel without netlink has no bridge to be their master.
            vec![]
        } else {
            self.fallback_neighbours()?
        };
        let mut free = BTreeSet::new();
        if wanted.alone {
            for m in self.links_matching(&Filter {
                alone: true,
                ..Filter::default()
            })? {
                free.insert(Link::parse(&m)?.index);
            }
        }
        let mut kept = vec![];
        for m in list {
            let n = Neighbour::parse(&m)?;
            if wanted.passes(&n) && (!wanted.alone || free.contains(&n.index)) {
                kept.push(m)
            }
        }
        Ok(kept)
    }
    fn neighbour_show(&mut self, mut words: Words) -> Result<()> {
        let wanted = self.neighbour_filter(&mut words)?;
        for m in self.neighbours(&wanted)? {
            self.neighbour_row(&m, wanted.device.is_none())?
        }
        self.out.close(self.w)
    }
    fn neighbour_row(&mut self, m: &Message, with_device: bool) -> Result<()> {
        let n = Neighbour::parse(m)?;
        let mut row = self.out.row();
        let to = self.address_text(n.to());
        let name = self.link_name(n.index)?;
        let kind = Self::paint(n.to());
        let hardware = n.attrs.get(HARDWARE).map(hexadecimal);
        if self.opt.brief {
            row.paint(kind, pad(&to, 40));
            row.put("dst", to);
            if with_device {
                row.paint(Some(Paint::Name), pad(&name, 17));
                row.put("dev", name)
            }
            if let Some(h) = hardware {
                row.paint(Some(Paint::Mac), &h);
                row.put("lladdr", h)
            }
            return self.out.emit(self.w, row);
        }
        row.paint(kind, [&to[..], b" "].concat());
        row.put("dst", to);
        if with_device {
            row.text("dev ");
            row.paint(Some(Paint::Name), [&name[..], b" "].concat());
            row.put("dev", name)
        }
        if let Some(h) = hardware {
            row.text("lladdr ");
            row.paint(Some(Paint::Mac), [&h[..], b" "].concat());
            row.put("lladdr", h)
        }
        let managed = n.attrs.u32(MORE_FLAGS).unwrap_or(0) & MANAGED != 0;
        for (on, name) in [
            (n.flags & ROUTER != 0, "router"),
            (n.flags & PROXY != 0, "proxy"),
            (managed, "managed"),
            (n.flags & LEARNED != 0, "extern_learn"),
        ] {
            if on {
                row.text(format!("{name} "));
                row.put(name, Json::Null)
            }
        }
        if self.opt.stats > 0 {
            if let Some([confirmed, used, updated, users]) = n.cache() {
                row.text(" ");
                if users != 0 {
                    row.number("refcnt", "ref", users)
                }
                let [used, confirmed, updated] = [used, confirmed, updated].map(|t| t / 100);
                row.text(format!("used {used}/{confirmed}/{updated}"));
                row.put("used", used);
                row.put("confirmed", confirmed);
                row.put("updated", updated)
            }
            if let Some(p) = n.attrs.u32(PROBES) {
                row.number("probes", "probes", p)
            }
        }
        if n.state != 0 {
            let list: Vec<_> = STATES
                .iter()
                .filter(|s| n.state & s.0 != 0)
                .map(|s| s.1)
                .collect();
            row.text(format!("{} ", list.join(" ")));
            row.put("state", Json::words(list))
        }
        if let Some(p) = n.attrs.u8(PROTOCOL) {
            let name = self.name(Set::Protocol, p.into())?;
            row.word("protocol", "proto", &name)
        }
        self.out.emit(self.w, row)
    }
    fn neighbour_flush(&mut self, mut words: Words) -> Result<()> {
        if words.0.is_empty() {
            return Err(say(&[b"Flush requires arguments."], 1));
        }
        let mut wanted = self.neighbour_filter(&mut words)?;
        // A flush spares the entries that no state was named for: the ones
        // set by hand, and the ones that need no resolution.
        wanted.states.get_or_insert(0xff & !(PERMANENT | NOARP));
        if !self.net.netlink() {
            return Err(unsupported());
        }
        self.flush("entries", |ip, first| {
            let mut list = vec![];
            for m in ip.neighbours(&wanted)? {
                if first && ip.opt.stats > 1 {
                    ip.neighbour_row(&m, wanted.device.is_none())?
                }
                let mut r = Request::new(DELETE, 0, &m.body[..HEADER]);
                r.attr(TO, Neighbour::parse(&m)?.to());
                list.push(r)
            }
            Ok(list)
        })
    }
    fn neighbour_get(&mut self, mut words: Words) -> Result<()> {
        let family = self.neighbour_family();
        let (mut to, mut dev, mut proxy) = (None, None, false);
        while let Some(key) = words.next() {
            match key {
                b"dev" => dev = Some(words.value()?),
                b"proxy" => {
                    proxy = true;
                    to = Some(Prefix::address(words.value()?, family)?)
                }
                _ => {
                    let word = if key == b"to" { words.value()? } else { key };
                    if to.is_some() {
                        return Err(garbage("to", word));
                    }
                    to = Some(Prefix::address(word, family)?)
                }
            }
        }
        let (Some(to), Some(dev)) = (to, dev) else {
            return Err(say(&[b"Device and address are required arguments."], 1));
        };
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let mut header = vec![to.family, 0, 0, 0];
        header.extend(self.index(dev)?.to_ne_bytes());
        header.extend([0, 0, if proxy { PROXY } else { 0 }, 0]);
        let mut r = Request::new(GET, 0, &header);
        r.attr(TO, &to.bytes);
        for m in self.ask(r)? {
            self.neighbour_row(&m, true)?
        }
        self.out.close(self.w)
    }

    fn neighbour_change(&mut self, kind: u16, flags: u16, mut words: Words) -> Result<()> {
        let family = self.neighbour_family();
        let (mut to, mut dev, mut hardware, mut protocol) = (None, None, None, None);
        let (mut chosen, mut bits, mut more) = (None, 0u8, 0u32);
        while let Some(key) = words.next() {
            match key {
                b"lladdr" => hardware = Some(crate::args::hardware(words.value()?)?),
                b"nud" => chosen = Some(state(words.value()?)?),
                b"proxy" => {
                    bits |= PROXY;
                    to = Some(Prefix::address(words.value()?, family)?)
                }
                b"router" => bits |= ROUTER,
                b"use" => bits |= USE,
                b"extern_learn" => bits |= LEARNED,
                b"managed" => more |= MANAGED,
                b"protocol" => {
                    let (word, why) = (words.value()?, "\"protocol\" value is invalid\n");
                    protocol = Some(self.byte(Set::Protocol, word, why)?)
                }
                b"dev" => dev = Some(words.value()?),
                b"help" => return Err(usage()),
                _ => {
                    let word = if key == b"to" { words.value()? } else { key };
                    if to.is_some() {
                        return Err(garbage("to", word));
                    }
                    to = Some(Prefix::address(word, family)?)
                }
            }
        }
        let (Some(to), Some(dev)) = (to, dev) else {
            return Err(say(
                &[b"Device and destination are required arguments."],
                255,
            ));
        };
        if !self.net.netlink() {
            // Breenix deletes one through arp(7)'s ioctl, and adds none.
            let four: std::result::Result<[u8; 4], _> = to.bytes[..].try_into();
            return match four {
                Ok(a) if kind == DELETE && bits == 0 => self.net.delete(a.into(), Some(dev)),
                _ => Err(unsupported()),
            };
        }
        let state = chosen.unwrap_or(if kind == DELETE {
            FAILED
        } else if bits & (USE | LEARNED) != 0 || more != 0 {
            0
        } else {
            PERMANENT
        });
        let mut header = vec![to.family, 0, 0, 0];
        header.extend(self.index(dev)?.to_ne_bytes());
        header.extend(state.to_ne_bytes());
        header.extend([bits, 0]);
        let mut r = Request::new(kind, flags, &header);
        r.attr(TO, &to.bytes);
        if let Some(h) = hardware {
            r.attr(HARDWARE, &h);
        }
        if let Some(p) = protocol {
            r.attr(PROTOCOL, &[p]);
        }
        if more != 0 {
            r.u32(MORE_FLAGS, more);
        }
        self.change(r, |_, _| Ok(()))
    }
}
