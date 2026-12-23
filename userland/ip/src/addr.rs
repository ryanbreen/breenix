//! ip address: ip-address(8). Attribute numbers are those of the kernel's
//! published rt-addr netlink specification.
use crate::args::*;
use crate::link::{Filter, Link};
use crate::names::Set;
use crate::out::{Json, Row};
use crate::{usage, Ip};
use bu_netcfg::kernel::{word, Attrs, Message, Request, CREATE, EXCLUSIVE, REPLACE};
use bu_netcfg::{glob, invalid, Result};
use std::collections::BTreeSet;
use std::io::{self, Write};

pub const NEW: u16 = 20;
const DELETE: u16 = 21;
const GET: u16 = 22;
const HEADER: usize = 8;
pub const ADDRESS: u16 = 1;
const LOCAL: u16 = 2;
pub const LABEL: u16 = 3;
pub const BROADCAST: u16 = 4;
const ANYCAST: u16 = 5;
pub const LIFETIMES: u16 = 6;
const FLAGS: u16 = 8;
const METRIC: u16 = 9;
const PROTOCOL: u16 = 11;
const FOREVER: u32 = u32::MAX;

const SECONDARY: u32 = 1;
const PERMANENT: u32 = 0x80;
/// Address flags by bit, in the order the reference prints them. An address
/// that is not permanent is `dynamic`.
const NAMES: [(u32, &str); 11] = [
    (0x02, "nodad"),
    (0x04, "optimistic"),
    (0x08, "dadfailed"),
    (0x10, "home"),
    (0x20, "deprecated"),
    (0x40, "tentative"),
    (PERMANENT, "permanent"),
    (0x100, "mngtmpaddr"),
    (0x200, "noprefixroute"),
    (0x400, "autojoin"),
    (0x800, "stable-privacy"),
];
fn flag(name: &[u8]) -> Option<u32> {
    let bit = NAMES.iter().find(|n| n.1.as_bytes() == name).map(|n| n.0);
    bit.or(matches!(name, b"secondary" | b"temporary").then_some(SECONDARY))
}

/// One address of a link.
struct Address<'a> {
    family: u8,
    len: u8,
    scope: u8,
    index: u32,
    flags: u32,
    local: &'a [u8],
    peer: Option<&'a [u8]>,
    attrs: Attrs<'a>,
}
impl<'a> Address<'a> {
    fn parse(m: &'a Message) -> Result<Self> {
        let b = &m.body;
        if m.kind != NEW && m.kind != DELETE || b.len() < HEADER {
            return Err(invalid());
        }
        let attrs = Attrs::parse(&b[HEADER..])?;
        let address = attrs.get(ADDRESS);
        let local = attrs.get(LOCAL).or(address).unwrap_or_default();
        Ok(Self {
            family: b[0],
            len: b[1],
            scope: b[3],
            index: word(b, 4).ok_or_else(invalid)?,
            flags: attrs.u32(FLAGS).unwrap_or(b[2].into()),
            local,
            peer: address.filter(|a| *a != local),
            attrs,
        })
    }
    fn lifetimes(&self) -> Option<(u32, u32)> {
        let v = self.attrs.get(LIFETIMES)?;
        Some((word(v, 4)?, word(v, 0)?))
    }
}

/// Which addresses a list or a flush takes.
#[derive(Default)]
struct Wanted {
    family: u8,
    scope: Option<u8>,
    to: Option<Prefix>,
    label: Option<Vec<u8>>,
    protocol: Option<u8>,
    /// Flags that must be set, and flags that must not be.
    set: u32,
    clear: u32,
}
impl Wanted {
    fn all(&self) -> bool {
        self.family == 0
            && self.scope.is_none()
            && self.to.is_none()
            && self.label.is_none()
            && self.protocol.is_none()
            && self.set | self.clear == 0
    }
    /// `name` is the address's link.
    fn passes(&self, a: &Address, name: &[u8]) -> bool {
        (self.family == 0 || self.family == a.family)
            && self.scope.is_none_or(|s| s == a.scope)
            && a.flags & self.set == self.set
            && a.flags & self.clear == 0
            && self.to.as_ref().is_none_or(|p| p.contains(a.local))
            // An address without a label goes by its link's name.
            && self.label.as_ref().is_none_or(|l| {
                glob(l, a.attrs.text(LABEL).unwrap_or(name))
            })
            && self.protocol.is_none_or(|p| a.attrs.u8(PROTOCOL).is_none_or(|have| have == p))
    }
}
impl Ip<'_> {
    pub fn address(&mut self, mut words: Words) -> Result<()> {
        let command = words.next().unwrap_or(b"show");
        let is = |full: &str| !command.is_empty() && full.as_bytes().starts_with(command);
        if is("add") {
            self.address_change(NEW, CREATE | EXCLUSIVE, words)
        } else if matches!(command, b"change" | b"chg") {
            self.address_change(NEW, REPLACE, words)
        } else if command == b"replace" {
            self.address_change(NEW, CREATE | REPLACE, words)
        } else if is("delete") {
            self.address_change(DELETE, 0, words)
        } else if is("show") || is("list") || matches!(command, b"lst" | b"ls") {
            self.address_show(words)
        } else if is("flush") {
            self.address_flush(words)
        } else if is("help") {
            Err(usage())
        } else {
            Err(unknown(command, "address"))
        }
    }

    fn address_filter(&mut self, words: &mut Words) -> Result<(Filter, Wanted)> {
        let mut links = Filter::default();
        let mut wanted = Wanted {
            family: match self.opt.family {
                BRIDGE => 0,
                f => f,
            },
            ..Wanted::default()
        };
        while let Some(key) = words.next() {
            match key {
                b"to" => {
                    let p = Prefix::parse(words.value()?, wanted.family)?;
                    // Without a family, `all` is no filter.
                    if p.family != 0 {
                        wanted.family = p.family;
                        wanted.to = Some(p)
                    }
                }
                b"scope" => {
                    let word = words.value()?;
                    wanted.scope = match word {
                        b"all" => None,
                        _ => Some(self.byte(Set::Scope, word, "invalid \"scope\"\n")?),
                    }
                }
                b"label" => wanted.label = Some(words.value()?.into()),
                b"proto" => {
                    let word = words.value()?;
                    let why = "\"proto\" value is invalid\n";
                    wanted.protocol = Some(self.byte(Set::AddressProtocol, word, why)?)
                }
                b"dynamic" => wanted.clear |= PERMANENT,
                b"-dynamic" => wanted.set |= PERMANENT,
                b"primary" => wanted.clear |= SECONDARY,
                b"-primary" => wanted.set |= SECONDARY,
                b"help" => return Err(usage()),
                _ => {
                    let negated = key.strip_prefix(b"-").and_then(flag);
                    if let Some(bit) = flag(key) {
                        wanted.set |= bit
                    } else if let Some(bit) = negated {
                        wanted.clear |= bit
                    } else if !links.take(self, key, words)? {
                        links.device(key, words)?
                    }
                }
            }
        }
        Ok((links, wanted))
    }
    fn addresses(&mut self, family: u8) -> Result<Vec<Message>> {
        if family == LINK {
            return Ok(vec![]);
        }
        if !self.net.netlink() {
            return self.fallback_addresses(family);
        }
        self.dump(GET, &[family, 0, 0, 0, 0, 0, 0, 0])
    }

    fn address_show(&mut self, mut words: Words) -> Result<()> {
        let (filter, wanted) = self.address_filter(&mut words)?;
        let links = self.links_matching(&filter)?;
        // A list of every link's IPv6 settings says less about the links.
        let short = self.opt.family == INET6 && filter.dev.is_none();
        let messages = self.addresses(wanted.family)?;
        let mut list = vec![];
        let mut have = BTreeSet::new();
        for m in &messages {
            let a = Address::parse(m)?;
            have.insert(a.index);
            let name = self.links.get(&a.index).map_or(&[][..], |l| &l.0);
            if wanted.passes(&a, name) {
                list.push(a)
            }
        }
        let known = matches!(self.opt.family, INET | INET6);
        for m in &links {
            let mut l = Link::parse(m)?;
            if short {
                l.shorten()
            }
            let mine: Vec<_> = list.iter().filter(|a| a.index == l.index).collect();
            // A filter drops a link whose addresses all fail it, but keeps
            // one with no address, except when it names a family.
            let family = known || wanted.to.is_some() || wanted.label.is_some();
            if mine.is_empty()
                && !wanted.all()
                && self.opt.family != LINK
                && (family || have.contains(&l.index))
            {
                continue;
            }
            if self.opt.oneline && !self.opt.brief && !self.opt.json {
                for a in mine {
                    let mut row = self.out.row();
                    self.address_line(&mut row, a)?;
                    self.out.emit(self.w, row)?
                }
                continue;
            }
            let row = self.address_row(&l, &wanted, &mine)?;
            self.out.emit(self.w, row)?
        }
        self.out.close(self.w)
    }
    /// One link and its addresses.
    fn address_row(&mut self, l: &Link, wanted: &Wanted, mine: &[&Address]) -> Result<Row> {
        let mut row = self.out.row();
        if wanted.label.is_none() || self.opt.brief || self.opt.json {
            self.link_heading(&mut row, l, false)?;
            let hardware = matches!(self.opt.family, 0 | LINK | BRIDGE) || self.opt.details;
            if !self.opt.brief && hardware && wanted.to.is_none() {
                row.text("\n");
                self.link_hardware(&mut row, l, false)?;
                self.link_alternatives(&mut row, l)?
            }
        }
        let mut json = vec![];
        for a in mine {
            if self.opt.brief {
                json.push(self.address_brief(&mut row, a)?);
                continue;
            }
            if !row.text.is_empty() {
                row.text("\n")
            }
            json.push(self.address_fields(&mut row, a)?)
        }
        row.put("addr_info", Json::Array(json));
        if !self.opt.brief {
            self.link_stats(&mut row, l)?
        }
        Ok(row)
    }
    fn address_brief(&mut self, row: &mut Row, a: &Address) -> Result<Json> {
        let local = self.address_text(a.local);
        let mut json = vec![("local", Json::Str(local.clone()))];
        row.paint(Self::paint(a.local), &local);
        if let Some(p) = a.peer {
            let peer = self.address_text(p);
            row.text(" peer ");
            row.paint(Self::paint(p), &peer);
            json.push(("address", peer.into()))
        }
        row.text(format!("/{} ", a.len));
        json.push(("prefixlen", u32::from(a.len).into()));
        if let Some(m) = a.attrs.u32(METRIC) {
            row.text(format!("metric {m} "));
            json.push(("metric", m.into()))
        }
        Ok(Json::Object(json))
    }
    /// `INDEX: NAME    inet ...`: an address on its own, with -oneline and
    /// for -echo.
    fn address_line(&mut self, row: &mut Row, a: &Address) -> Result<()> {
        let name = self.link_name(a.index)?;
        row.text(format!("{}: ", a.index));
        row.text(&name);
        let mut own = self.out.row();
        let Json::Object(fields) = self.address_fields(&mut own, a)? else {
            return Err(invalid());
        };
        row.text(own.text);
        row.put("index", a.index);
        row.put("dev", name);
        row.json.extend(fields);
        Ok(())
    }
    fn address_fields(&mut self, row: &mut Row, a: &Address) -> Result<Json> {
        let mut own = self.out.row();
        let family = match a.family {
            INET => "inet".into(),
            INET6 => "inet6".into(),
            n => format!("family {n}"),
        };
        own.text(format!("    {family} "));
        own.put("family", family);
        let local = self.address_text(a.local);
        own.paint(Self::paint(a.local), &local);
        own.put("local", local);
        if let Some(p) = a.peer {
            let peer = self.address_text(p);
            own.text(" peer ");
            own.paint(Self::paint(p), &peer);
            own.put("address", peer)
        }
        own.text(format!("/{} ", a.len));
        own.put("prefixlen", u32::from(a.len));
        if let Some(m) = a.attrs.u32(METRIC) {
            own.number("metric", "metric", m)
        }
        for (attr, word, key) in [
            (BROADCAST, "brd ", "broadcast"),
            (ANYCAST, "any ", "anycast"),
        ] {
            if let Some(b) = a.attrs.get(attr) {
                let text = self.address_text(b);
                own.text(word);
                own.paint(Self::paint(b), [&text[..], b" "].concat());
                own.put(key, text)
            }
        }
        let scope = self.name(Set::Scope, a.scope.into())?;
        own.word("scope", "scope", &scope);
        if a.flags & SECONDARY != 0 {
            let name = if a.family == INET6 {
                "temporary"
            } else {
                "secondary"
            };
            own.put(name, Json::True);
            own.text(format!("{name} "))
        }
        for (bit, name) in NAMES {
            let (on, name) = match bit {
                PERMANENT => (a.flags & bit == 0, "dynamic"),
                _ => (a.flags & bit != 0, name),
            };
            if on {
                own.put(name, Json::True);
                own.text(format!("{name} "))
            }
        }
        if let Some(p) = a.attrs.u8(PROTOCOL) {
            let name = self.names.name(self.net, Set::AddressProtocol, p.into())?;
            let name = name.unwrap_or_else(|| format!("{p:#x}").into());
            own.word("protocol", "proto", &name)
        }
        if let Some(label) = a.attrs.text(LABEL) {
            own.put("label", label);
            own.text(label)
        }
        if let Some((valid, preferred)) = a.lifetimes() {
            let text = |n: u32| match n {
                FOREVER => "forever".into(),
                n => format!("{n}sec"),
            };
            own.text(format!(
                "\n       valid_lft {} preferred_lft {}",
                text(valid),
                text(preferred)
            ));
            own.put("valid_life_time", valid);
            own.put("preferred_life_time", preferred)
        }
        row.text(own.text);
        Ok(Json::Object(own.json))
    }
    /// Print the address that a change recorded.
    fn address_echo(&mut self, m: &Message) -> Result<()> {
        let a = Address::parse(m)?;
        let mut row = self.out.row();
        if m.kind == DELETE {
            row.text("Deleted ");
            row.put("deleted", Json::True)
        }
        self.address_line(&mut row, &a)?;
        self.out.emit(self.w, row)
    }

    fn address_flush(&mut self, mut words: Words) -> Result<()> {
        if words.0.is_empty() {
            return Err(say(&[b"Flush requires arguments."], 1));
        }
        let (filter, wanted) = self.address_filter(&mut words)?;
        if !self.net.netlink() {
            return Err(unsupported());
        }
        self.flush("addresses", |ip, first| {
            let mut links = BTreeSet::new();
            for m in ip.links_matching(&filter)? {
                links.insert(Link::parse(&m)?.index);
            }
            let mut list = vec![];
            for m in ip.addresses(wanted.family)? {
                let a = Address::parse(&m)?;
                let name = ip.links.get(&a.index).map_or(&[][..], |l| &l.0);
                if !links.contains(&a.index) || !wanted.passes(&a, name) {
                    continue;
                }
                if first && ip.opt.stats > 1 {
                    let mut row = ip.out.row();
                    ip.address_line(&mut row, &a)?;
                    ip.out.emit(ip.w, row)?
                }
                let mut r = Request::new(DELETE, 0, &m.body[..HEADER]);
                for attr in [LOCAL, ADDRESS] {
                    if let Some(v) = a.attrs.get(attr) {
                        r.attr(attr, v);
                    }
                }
                list.push(r)
            }
            Ok(list)
        })
    }

    fn address_change(&mut self, kind: u16, flags: u16, mut words: Words) -> Result<()> {
        let family = match self.opt.family {
            f @ (INET | INET6) => f,
            _ => 0,
        };
        let (mut local, mut peer, mut dev) = (None, None, None);
        let (mut broadcast, mut anycast, mut label) = (None, None, None);
        let (mut scope, mut metric, mut protocol) = (None, None, None);
        let (mut valid, mut preferred) = (None, None);
        let mut bits = 0;
        while let Some(key) = words.next() {
            match key {
                b"peer" | b"remote" => peer = Some(Prefix::parse(words.value()?, family)?),
                b"broadcast" | b"brd" => broadcast = Some(words.value()?),
                b"anycast" => anycast = Some(Prefix::address(words.value()?, family)?.bytes),
                b"scope" => {
                    let word = words.value()?;
                    scope = Some(self.byte(Set::Scope, word, "invalid scope value.")?)
                }
                b"dev" => dev = Some(words.value()?),
                b"label" => label = Some(words.value()?),
                b"metric" | b"priority" | b"preference" => {
                    metric = Some(words.number("\"metric\" value is invalid\n")?)
                }
                b"valid_lft" => valid = Some(lifetime(words.value()?, "valid_lft")?),
                b"preferred_lft" => preferred = Some(lifetime(words.value()?, "preferred_lft")?),
                b"proto" => {
                    let word = words.value()?;
                    let why = "\"proto\" value is invalid\n";
                    protocol = Some(self.byte(Set::AddressProtocol, word, why)?)
                }
                b"home" | b"nodad" | b"optimistic" | b"mngtmpaddr" | b"noprefixroute"
                | b"autojoin" => bits |= flag(key).unwrap_or(0),
                _ => {
                    let word = if key == b"local" { words.value()? } else { key };
                    if local.is_some() {
                        return Err(garbage("local", word));
                    }
                    local = Some((Prefix::parse(word, family)?, word))
                }
            }
        }
        let dev = dev.ok_or_else(|| {
            say(
                &[b"Not enough information: \"dev\" argument is required."],
                1,
            )
        })?;
        if let (Some(v), Some(p)) = (valid, preferred) {
            if p > v {
                return Err(say(&[b"preferred_lft is greater than valid_lft"], 1));
            }
        }
        if bits & 0x400 != 0 {
            let group = local.as_ref().is_some_and(|(p, _)| match p.bytes[..] {
                [first, _, _, _] => (224..240).contains(&first),
                [first, ..] => first == 0xff,
                [] => false,
            });
            if !group {
                return Err(say(&[b"autojoin needs multicast address"], 1));
            }
        }
        let mut exact = true;
        if let Some((p, word)) = local
            .as_ref()
            .filter(|(p, _)| kind == DELETE && p.whole && peer.is_none())
        {
            exact = p.family != INET;
            let most = p.bytes.len() * 8;
            let mut err = io::stderr().lock();
            err.write_all(
                b"Warning: Executing wildcard deletion to stay compatible with old scripts.\n\
                  \x20        Explicitly specify the prefix length (",
            )?;
            err.write_all(word)?;
            write!(
                err,
                "/{most}) to avoid this warning.\n\
                 \x20        This special behaviour is likely to disappear in further releases,\n\
                 \x20        fix your scripts!\n"
            )?;
        }
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let own = local.as_ref().map(|(p, _)| p.clone());
        let kind_of = own.as_ref().map_or(family, |p| p.family);
        // The prefix length is the peer's when there is one.
        let len = peer.as_ref().or(own.as_ref()).map_or(0, |p| p.len);
        let scope = scope.unwrap_or_else(|| match own.as_ref().map(|p| &p.bytes[..]) {
            // An address in 127/8 never leaves the host.
            Some([127, _, _, _]) if kind != DELETE => 254,
            _ => 0,
        });
        let index = self.index(dev)?;
        let mut header = vec![kind_of, len, bits as u8, scope];
        header.extend(index.to_ne_bytes());
        let mut r = Request::new(kind, flags, &header);
        if let Some(p) = &own {
            r.attr(LOCAL, &p.bytes);
            // Without this attribute, the kernel ignores the prefix length.
            if exact {
                r.attr(ADDRESS, peer.as_ref().map_or(&p.bytes, |p| &p.bytes));
            }
        }
        if let Some(b) = broadcast {
            let bytes = match (b, &own) {
                (b"+" | b"-", Some(p)) if p.bytes.len() == 4 => {
                    let host = u32::MAX.checked_shr(len.into()).unwrap_or(0);
                    let mine = p.bytes[..].try_into().map_err(|_| invalid())?;
                    let mine = u32::from_be_bytes(mine);
                    let all = if b == b"+" { mine | host } else { mine & !host };
                    all.to_be_bytes().to_vec()
                }
                (b"+" | b"-", _) => {
                    return Err(say(&[b"Broadcast can be set only for IPv4 addresses"], 1))
                }
                _ => Prefix::address(b, kind_of)?.bytes,
            };
            r.attr(BROADCAST, &bytes);
        }
        if let Some(a) = anycast {
            r.attr(ANYCAST, &a);
        }
        if let Some(l) = label {
            r.name(LABEL, l);
        }
        if let Some(m) = metric {
            r.u32(METRIC, m);
        }
        if let Some(p) = protocol {
            r.attr(PROTOCOL, &[p]);
        }
        if bits != 0 {
            r.u32(FLAGS, bits);
        }
        if valid.is_some() || preferred.is_some() {
            let times = [preferred.unwrap_or(FOREVER), valid.unwrap_or(FOREVER), 0, 0];
            r.attr(LIFETIMES, &times.map(u32::to_ne_bytes).concat());
        }
        self.change(r, Self::address_echo)
    }
}
fn lifetime(word: &[u8], option: &str) -> Result<u32> {
    match word {
        b"forever" => Ok(FOREVER),
        _ => number(word).ok_or_else(|| wrong(word, &format!("{option} value"))),
    }
}
