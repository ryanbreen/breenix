//! ip rule: ip-rule(8). Attribute numbers are those of the kernel's published
//! rt-rule netlink specification. Breenix routes without policy rules.
use crate::args::*;
use crate::names::Set;
use crate::out::{Json, Paint, Row};
use crate::route::{kind_name, transport};
use crate::{usage, Ip};
use bu_netcfg::kernel::{word, Attrs, Message, Request, CREATE, EXCLUSIVE};
use bu_netcfg::{invalid, Result};

const NEW: u16 = 32;
const DELETE: u16 = 33;
const GET: u16 = 34;
/// The size of struct fib_rule_hdr.
const HEADER: usize = 12;
const TO: u16 = 1;
const FROM: u16 = 2;
const INPUT: u16 = 3;
const GOTO: u16 = 4;
const PRIORITY: u16 = 6;
const MARK: u16 = 10;
const REALMS: u16 = 11;
const TUNNEL: u16 = 12;
const SUPPRESS_GROUP: u16 = 13;
const SUPPRESS_LENGTH: u16 = 14;
const TABLE: u16 = 15;
const MARK_MASK: u16 = 16;
const OUTPUT: u16 = 17;
const L3MDEV: u16 = 19;
const USERS: u16 = 20;
const PROTOCOL: u16 = 21;
const TRANSPORT: u16 = 22;
const SOURCE_PORTS: u16 = 23;
const DESTINATION_PORTS: u16 = 24;
const CODE_POINT: u16 = 25;
const SOURCE_PORT_MASK: u16 = 28;
const DESTINATION_PORT_MASK: u16 = 29;
const CODE_POINT_MASK: u16 = 30;

const LOOKUP: u8 = 1;
const JUMP: u8 = 2;
const NOP: u8 = 3;
const INVERT: u32 = 2;
/// Named devices that do not exist now: fib_rule_hdr's flags.
const INPUT_DETACHED: u32 = 8;
const OUTPUT_DETACHED: u32 = 16;

struct Rule<'a> {
    to_len: u8,
    from_len: u8,
    tos: u8,
    table: u32,
    action: u8,
    flags: u32,
    attrs: Attrs<'a>,
}
impl<'a> Rule<'a> {
    fn parse(m: &'a Message) -> Result<Self> {
        let b = &m.body;
        if m.kind != NEW && m.kind != DELETE || b.len() < HEADER {
            return Err(invalid());
        }
        let attrs = Attrs::parse(&b[HEADER..])?;
        Ok(Self {
            to_len: b[1],
            from_len: b[2],
            tos: b[3],
            table: attrs.u32(TABLE).unwrap_or(b[4].into()),
            action: b[7],
            flags: word(b, 8).ok_or_else(invalid)?,
            attrs,
        })
    }
    fn priority(&self) -> u32 {
        self.attrs.u32(PRIORITY).unwrap_or(0)
    }
    /// A range of two 16-bit numbers in host order.
    fn ports(&self, attr: u16) -> Option<(u16, u16)> {
        let b: [u8; 4] = self.attrs.get(attr)?.try_into().ok()?;
        Some((
            u16::from_ne_bytes([b[0], b[1]]),
            u16::from_ne_bytes([b[2], b[3]]),
        ))
    }
}

/// The selectors and action of a rule, as arguments give them. A list and a
/// flush use the same words as a filter.
#[derive(Default)]
struct Spec<'a> {
    not: bool,
    from: Option<Prefix>,
    to: Option<Prefix>,
    priority: Option<u32>,
    tos: Option<u8>,
    dscp: Option<(u8, u8)>,
    mark: Option<(u32, Option<u32>)>,
    realms: Option<u32>,
    table: Option<u32>,
    input: Option<&'a [u8]>,
    output: Option<&'a [u8]>,
    users: Option<(u32, u32)>,
    protocol: Option<u8>,
    transport: Option<u8>,
    source_ports: Option<Ports>,
    destination_ports: Option<Ports>,
    tunnel: Option<u32>,
    suppress_length: Option<u32>,
    suppress_group: Option<u32>,
    l3mdev: bool,
    action: Option<u8>,
    jump: Option<u32>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Ports {
    first: u16,
    last: u16,
    mask: Option<u16>,
}
fn ports(word: &[u8], name: &str) -> Result<Ports> {
    let bad = || wrong(word, &format!("invalid \"{name}\"\n"));
    let short = |n: u32| u16::try_from(n).map_err(|_| bad());
    if word.contains(&b'/') {
        let (port, mask) = pair(word, b'/').ok_or_else(bad)?;
        let port = short(port)?;
        return Ok(Ports {
            first: port,
            last: port,
            mask: Some(short(mask)?),
        });
    }
    let (first, last) = pair(word, b'-').ok_or_else(bad)?;
    Ok(Ports {
        first: short(first)?,
        last: short(last)?,
        mask: None,
    })
}
impl<'a> Spec<'a> {
    fn read(&mut self, ip: &mut Ip, words: &mut Words<'a>, filter: bool) -> Result<()> {
        let family = match ip.opt.family {
            f @ (INET | INET6) => f,
            _ if filter => INET,
            _ => 0,
        };
        // Only a selector chooses rules. What a rule does with a packet is no
        // filter: a list or a flush takes such a word for a prefix, and
        // refuses it.
        let action = |word: &[u8]| {
            matches!(
                word,
                b"realms"
                    | b"suppress_prefixlength"
                    | b"sup_pl"
                    | b"suppress_ifgroup"
                    | b"sup_group"
                    | b"goto"
                    | b"nop"
                    | b"help"
            )
        };
        while let Some(key) = words.next() {
            match key {
                _ if filter && action(key) => self.to = Some(Prefix::parse(key, family)?),
                b"not" => self.not = true,
                b"from" => self.from = Some(Prefix::parse(words.value()?, family)?),
                b"to" => self.to = Some(Prefix::parse(words.value()?, family)?),
                b"preference" | b"pref" | b"order" | b"priority" | b"prio" => {
                    self.priority = Some(words.number("preference value is invalid\n")?)
                }
                b"tos" | b"dsfield" => {
                    let word = words.value()?;
                    self.tos = Some(ip.byte(Set::Field, word, "TOS value is invalid\n")?)
                }
                b"dscp" => {
                    let word = words.value()?;
                    let (n, mask) = if word.contains(&b'/') {
                        pair(word, b'/').unzip()
                    } else {
                        (number(word), Some(0x3f))
                    };
                    let both = n.zip(mask).filter(|(n, m)| n | m < 64);
                    let (n, m) = both.ok_or_else(|| wrong(word, "invalid dscp\n"))?;
                    self.dscp = Some((n as u8, m as u8))
                }
                b"fwmark" => {
                    let word = words.value()?;
                    let bad = || wrong(word, "fwmark value is invalid\n");
                    let mask = word.contains(&b'/');
                    let (mark, other) = pair(word, b'/').ok_or_else(bad)?;
                    self.mark = Some((mark, mask.then_some(other)))
                }
                b"realms" => self.realms = Some(ip.realms(words.value()?, "invalid realms\n")?.0),
                b"protocol" => {
                    let word = words.value()?;
                    let why = if filter {
                        "invalid \"protocol\"\n"
                    } else {
                        "\"protocol\" value is invalid\n"
                    };
                    self.protocol = if filter && word == b"all" {
                        None
                    } else {
                        Some(ip.byte(Set::Protocol, word, why)?)
                    }
                }
                b"table" | b"lookup" => {
                    let word = words.value()?;
                    let why = if filter {
                        "table id value is invalid\n"
                    } else {
                        "invalid table ID\n"
                    };
                    self.table = Some(ip.numbered(Set::Table, word, why)?)
                }
                b"iif" | b"dev" => {
                    let what = "\"iif\"/\"dev\"";
                    self.input = Some(interface(words.value()?, what, LONGEST)?)
                }
                b"oif" => self.output = Some(interface(words.value()?, "\"oif\"", LONGEST)?),
                b"l3mdev" => self.l3mdev = true,
                b"uidrange" => {
                    let word = words.value()?;
                    let range = pair(word, b'-').filter(|_| word.contains(&b'-'));
                    self.users = Some(range.ok_or_else(|| wrong(word, "invalid UID range\n"))?)
                }
                b"tun_id" => {
                    let why = if filter {
                        "\"tun_id\" value is invalid\n"
                    } else {
                        "invalid \"tun_id\"\n"
                    };
                    self.tunnel = Some(words.number(why)?)
                }
                b"ipproto" => {
                    let word = words.value()?;
                    let why = "Invalid \"ipproto\" value\n";
                    self.transport = Some(transport(word).ok_or_else(|| wrong(word, why))?)
                }
                b"sport" => self.source_ports = Some(ports(words.value()?, "sport")?),
                b"dport" => self.destination_ports = Some(ports(words.value()?, "dport")?),
                b"suppress_prefixlength" | b"sup_pl" => {
                    let why = "suppress_prefixlength value is invalid\n";
                    self.suppress_length = Some(words.number(why)?)
                }
                b"suppress_ifgroup" | b"sup_group" => {
                    let word = words.value()?;
                    let why = "Invalid \"suppress_ifgroup\" value\n";
                    self.suppress_group = Some(ip.numbered(Set::Group, word, why)?)
                }
                b"goto" => {
                    self.jump = Some(words.number("invalid target\n")?);
                    self.action = Some(JUMP)
                }
                b"nop" => self.action = Some(NOP),
                b"help" => return Err(usage()),
                _ if filter => self.to = Some(Prefix::parse(key, family)?),
                _ => {
                    let word = if key == b"type" { words.value()? } else { key };
                    let kind = crate::route::kind_number(word);
                    let why = "Failed to parse rule type";
                    self.action = Some(kind.ok_or_else(|| wrong(word, why))?)
                }
            }
        }
        Ok(())
    }
    /// Whether a filter takes a rule. A prefix of no length, and a zero in
    /// place of a table, a mark, a tunnel, or an ipproto, take every rule.
    fn admits(&self, r: &Rule) -> bool {
        let a = &r.attrs;
        let within = |want: &Option<Prefix>, attr: u16, len: u8| {
            want.as_ref().is_none_or(|p| {
                p.len == 0 || len >= p.len && a.get(attr).is_some_and(|b| p.contains(b))
            })
        };
        // One port has a mask, of every bit when none is given. A range has none.
        let ports = |want: Option<Ports>, attr: u16, mask: u16| {
            want.is_none_or(|p| {
                r.ports(attr) == Some((p.first, p.last))
                    && (p.first != p.last
                        || a.u16(mask).unwrap_or(u16::MAX) == p.mask.unwrap_or(u16::MAX))
            })
        };
        (!self.not || r.flags & INVERT != 0)
            && within(&self.from, FROM, r.from_len)
            && within(&self.to, TO, r.to_len)
            && self.priority.is_none_or(|p| p == r.priority())
            && self.tos.is_none_or(|t| t == r.tos)
            && self.dscp.is_none_or(|(d, m)| {
                m == 0 || a.u8(CODE_POINT) == Some(d) && a.u8(CODE_POINT_MASK).unwrap_or(0x3f) == m
            })
            && self.mark.is_none_or(|(m, mask)| {
                (m == 0 || a.u32(MARK) == Some(m))
                    && mask.is_none_or(|k| k == 0 || a.u32(MARK_MASK) == Some(k))
            })
            && self.table.is_none_or(|t| t == 0 || t == r.table)
            && self.input.is_none_or(|i| a.text(INPUT) == Some(i))
            && self.output.is_none_or(|o| a.text(OUTPUT) == Some(o))
            && (!self.l3mdev || a.u8(L3MDEV).unwrap_or(0) != 0)
            && self.users.is_none_or(|(x, y)| {
                a.get(USERS)
                    .is_some_and(|u| (word(u, 0), word(u, 4)) == (Some(x), Some(y)))
            })
            && self
                .transport
                .is_none_or(|t| t == 0 || a.u8(TRANSPORT) == Some(t))
            && self
                .tunnel
                .is_none_or(|t| t == 0 || tunnel(a) == Some(t.into()))
            && ports(self.source_ports, SOURCE_PORTS, SOURCE_PORT_MASK)
            && ports(
                self.destination_ports,
                DESTINATION_PORTS,
                DESTINATION_PORT_MASK,
            )
    }
    fn request(&self, kind: u16, flags: u16, family: u8) -> Request {
        let table = self.table.unwrap_or(0);
        // A new rule looks a table up: the main one when none is named.
        let table = if table == 0 && kind == NEW && !self.l3mdev && self.action.is_none() {
            254
        } else {
            table
        };
        let action = match self.action {
            Some(1) | None if self.table.is_some() || kind == NEW => LOOKUP,
            other => other.unwrap_or(0),
        };
        let mut header = vec![
            family,
            self.to.as_ref().map_or(0, |p| p.len),
            self.from.as_ref().map_or(0, |p| p.len),
            self.tos.unwrap_or(0),
            u8::try_from(table).unwrap_or(0),
            0,
            0,
            action,
        ];
        header.extend(if self.not { INVERT } else { 0 }.to_ne_bytes());
        let mut r = Request::new(kind, flags, &header);
        for (attr, prefix) in [(FROM, &self.from), (TO, &self.to)] {
            if let Some(p) = prefix.as_ref().filter(|p| p.len != 0) {
                r.attr(attr, &p.bytes);
            }
        }
        for (attr, value) in [
            (PRIORITY, self.priority),
            (MARK, self.mark.map(|m| m.0)),
            (MARK_MASK, self.mark.and_then(|m| m.1)),
            (REALMS, self.realms),
            (TABLE, Some(table).filter(|&t| t > 255)),
            (SUPPRESS_LENGTH, self.suppress_length),
            (SUPPRESS_GROUP, self.suppress_group),
            (GOTO, self.jump),
        ] {
            if let Some(n) = value {
                r.u32(attr, n);
            }
        }
        for (attr, name) in [(INPUT, self.input), (OUTPUT, self.output)] {
            if let Some(n) = name {
                r.name(attr, n);
            }
        }
        for (attr, value) in [
            (PROTOCOL, self.protocol),
            (TRANSPORT, self.transport),
            (L3MDEV, self.l3mdev.then_some(1)),
            (CODE_POINT, self.dscp.map(|d| d.0)),
            (
                CODE_POINT_MASK,
                self.dscp.map(|d| d.1).filter(|&m| m != 0x3f),
            ),
        ] {
            if let Some(n) = value {
                r.attr(attr, &[n]);
            }
        }
        if let Some((a, b)) = self.users {
            r.attr(USERS, &[a, b].map(u32::to_ne_bytes).concat());
        }
        if let Some(t) = self.tunnel {
            // The one number in network order.
            r.attr(TUNNEL, &u64::from(t).to_be_bytes());
        }
        for (attr, mask, range) in [
            (SOURCE_PORTS, SOURCE_PORT_MASK, self.source_ports),
            (
                DESTINATION_PORTS,
                DESTINATION_PORT_MASK,
                self.destination_ports,
            ),
        ] {
            let Some(p) = range else { continue };
            r.attr(attr, &[p.first, p.last].map(u16::to_ne_bytes).concat());
            if let Some(m) = p.mask {
                r.attr(mask, &m.to_ne_bytes());
            }
        }
        r
    }
}
/// A number in hexadecimal. Zero has no 0x before it.
fn hex(n: u32) -> String {
    if n == 0 {
        "0".into()
    } else {
        format!("{n:#x}")
    }
}
fn tunnel(attrs: &Attrs) -> Option<u64> {
    Some(u64::from_be_bytes(attrs.get(TUNNEL)?.try_into().ok()?))
}

impl Ip<'_> {
    pub fn rule(&mut self, mut words: Words) -> Result<()> {
        let command = words.next().unwrap_or(b"show");
        let is = |full: &str| !command.is_empty() && full.as_bytes().starts_with(command);
        if is("list") || is("show") || matches!(command, b"lst" | b"ls") {
            self.rule_show(words)
        } else if is("add") {
            self.rule_change(NEW, CREATE | EXCLUSIVE, "add", words)
        } else if is("delete") {
            self.rule_change(DELETE, 0, "del", words)
        } else if is("flush") {
            self.rule_flush(words)
        } else if is("help") {
            Err(usage())
        } else {
            Err(unknown(command, "rule"))
        }
    }
    fn rule_family(&self) -> u8 {
        if self.opt.family == INET6 {
            INET6
        } else {
            INET
        }
    }
    fn rules(&mut self, spec: &Spec) -> Result<Vec<Message>> {
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let mut header = [0; HEADER];
        header[0] = self.rule_family();
        let mut kept = vec![];
        for m in self.dump(GET, &header)? {
            if m.kind == NEW && spec.admits(&Rule::parse(&m)?) {
                kept.push(m)
            }
        }
        Ok(kept)
    }
    fn rule_show(&mut self, mut words: Words) -> Result<()> {
        let mut spec = Spec::default();
        spec.read(self, &mut words, true)?;
        for m in self.rules(&spec)? {
            self.rule_row(&m)?
        }
        self.out.close(self.w)
    }
    fn rule_flush(&mut self, mut words: Words) -> Result<()> {
        let mut spec = Spec::default();
        spec.read(self, &mut words, true)?;
        let mut list = vec![];
        for m in self.rules(&spec)? {
            let r = Rule::parse(&m)?;
            // The first rule finds the host's own addresses: it stays.
            let mine = spec
                .protocol
                .is_none_or(|p| r.attrs.u8(PROTOCOL) == Some(p));
            if r.priority() != 0 && mine {
                let mut d = Request::new(DELETE, 0, &m.body[..HEADER]);
                d.raw(&m.body[HEADER..]);
                list.push(d)
            }
        }
        for r in list {
            self.ask(r)?;
        }
        Ok(())
    }
    fn rule_change(&mut self, kind: u16, flags: u16, name: &str, mut words: Words) -> Result<()> {
        if words.0.is_empty() {
            let text = format!("\"ip rule {name}\" requires arguments.");
            return Err(say(&[text.as_bytes()], 1));
        }
        let mut spec = Spec::default();
        spec.read(self, &mut words, false)?;
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let r = spec.request(kind, flags, self.rule_family());
        self.change(r, Self::rule_row)
    }

    fn rule_prefix(
        &mut self,
        row: &mut Row,
        keys: [&'static str; 2],
        attr: u16,
        len: u8,
        r: &Rule,
    ) {
        let Some(bytes) = r.attrs.get(attr).filter(|_| len != 0) else {
            return;
        };
        let text = self.address_text(bytes);
        row.paint(Self::paint(bytes), &text);
        row.put(keys[0], text);
        if usize::from(len) != bytes.len() * 8 {
            row.text(format!("/{len}"));
            row.put(keys[1], u32::from(len))
        }
    }
    fn rule_row(&mut self, m: &Message) -> Result<()> {
        let r = Rule::parse(m)?;
        let mut row = self.out.row();
        if m.kind == DELETE {
            row.text("Deleted ");
            row.put("deleted", Json::True)
        }
        row.text(format!("{}:\t", r.priority()));
        row.put("priority", r.priority());
        if r.flags & INVERT != 0 {
            row.text("not ");
            row.put("not", Json::Null)
        }
        row.text("from ");
        if r.from_len == 0 {
            row.text("all");
            row.put("src", "all")
        }
        self.rule_prefix(&mut row, ["src", "srclen"], FROM, r.from_len, &r);
        if r.to_len != 0 {
            row.text(" to ");
            self.rule_prefix(&mut row, ["dst", "dstlen"], TO, r.to_len, &r)
        }
        // Every later field follows a blank of its own.
        let say = |row: &mut Row, key: &'static str, text: String, value: Json| {
            row.text(format!(" {text}"));
            row.put(key, value)
        };
        if r.tos != 0 {
            let name = self.names.name(self.net, Set::Field, r.tos.into())?;
            let name = name.unwrap_or_else(|| format!("{:#04x}", r.tos).into());
            row.text([b" tos ", &name[..]].concat());
            row.put("tos", name)
        }
        let mark = r.attrs.u32(MARK).unwrap_or(0);
        let mask = r.attrs.u32(MARK_MASK).unwrap_or(0);
        if mark != 0 || mask != 0 {
            say(
                &mut row,
                "fwmark",
                format!("fwmark {}", hex(mark)),
                hex(mark).into(),
            );
            if mask != u32::MAX {
                row.text(format!("/{}", hex(mask)));
                row.put("fwmask", hex(mask))
            }
        }
        for (attr, name, gone, bit) in [
            (INPUT, "iif", "iif_detached", INPUT_DETACHED),
            (OUTPUT, "oif", "oif_detached", OUTPUT_DETACHED),
        ] {
            if let Some(dev) = r.attrs.text(attr) {
                row.text(format!(" {name} "));
                row.paint(Some(Paint::Name), dev);
                row.put(name, dev);
                if r.flags & bit != 0 {
                    say(&mut row, gone, "[detached]".into(), Json::Null)
                }
            }
        }
        if let Some(u) = r.attrs.get(USERS) {
            let (a, b) = (word(u, 0).unwrap_or(0), word(u, 4).unwrap_or(0));
            say(&mut row, "uid_start", format!("uidrange {a}-{b}"), a.into());
            row.put("uid_end", b)
        }
        if let Some(p) = r.attrs.u8(TRANSPORT) {
            let known = [
                (1, "icmp"),
                (6, "tcp"),
                (17, "udp"),
                (58, "ipv6-icmp"),
                (132, "sctp"),
            ];
            let name = match known
                .iter()
                .find(|k| k.0 == p)
                .filter(|_| !self.opt.numeric)
            {
                Some(k) => k.1.to_string(),
                None => format!("ipproto-{p}"),
            };
            say(&mut row, "ipproto", format!("ipproto {name}"), name.into())
        }
        for (attr, mask, keys) in [
            (
                SOURCE_PORTS,
                SOURCE_PORT_MASK,
                ["sport", "sport_mask", "sport_start", "sport_end"],
            ),
            (
                DESTINATION_PORTS,
                DESTINATION_PORT_MASK,
                ["dport", "dport_mask", "dport_start", "dport_end"],
            ),
        ] {
            let Some((a, b)) = r.ports(attr) else {
                continue;
            };
            if a == b {
                let mask = r.attrs.u16(mask);
                // Beside a mask the port is in hexadecimal too, but not in JSON.
                row.text(match mask.filter(|&m| m != u16::MAX) {
                    Some(m) => format!(" {} {}/{}", keys[0], hex(a.into()), hex(m.into())),
                    None => format!(" {} {a}", keys[0]),
                });
                row.put(keys[0], u32::from(a));
                if let Some(m) = mask {
                    row.put(keys[1], hex(m.into()))
                }
            } else {
                row.text(format!(" {} {a}-{b}", keys[0]));
                row.put(keys[2], u32::from(a));
                row.put(keys[3], u32::from(b))
            }
        }
        if let Some(t) = tunnel(&r.attrs) {
            say(&mut row, "tun_id", format!("tun_id {t}"), t.into())
        }
        self.rule_action(&mut row, &r)?;
        self.out.emit(self.w, row)
    }
    fn rule_action(&mut self, row: &mut Row, r: &Rule) -> Result<()> {
        if r.attrs.u8(L3MDEV).unwrap_or(0) != 0 {
            row.text(" lookup [l3mdev-table]");
            row.put("l3mdev", Json::Null)
        } else if r.action == LOOKUP {
            let name = self.name(Set::Table, r.table)?;
            row.text([b" lookup ", &name[..]].concat());
            row.put("table", name)
        }
        if let Some(n) = r.attrs.u32(SUPPRESS_LENGTH).filter(|&n| n != u32::MAX) {
            row.text(format!(" suppress_prefixlength {n}"));
            row.put("suppress_prefixlen", n)
        }
        if let Some(n) = r.attrs.u32(SUPPRESS_GROUP).filter(|&n| n != u32::MAX) {
            let name = self.name(Set::Group, n)?;
            row.text([b" suppress_ifgroup ", &name[..]].concat());
            row.put("suppress_ifgroup", name)
        }
        if let Some(n) = r.attrs.u32(REALMS) {
            row.text(" realms ");
            if n >> 16 != 0 {
                let from = self.name(Set::Realm, n >> 16)?;
                row.text([&from[..], b"/"].concat());
                row.put("flow_from", from)
            }
            let to = self.name(Set::Realm, n & 0xffff)?;
            row.text(&to);
            row.put("flow_to", to)
        }
        match r.action {
            LOOKUP | 0 => (),
            JUMP => {
                let to = r.attrs.u32(GOTO).unwrap_or(0);
                row.text(format!(" goto {to}"));
                row.put("goto", to);
                // fib_rule_hdr's flag for a target that does not exist.
                if r.flags & 4 != 0 {
                    row.text(" [unresolved]");
                    row.put("unresolved", Json::Null)
                }
            }
            NOP => {
                row.text(" nop");
                row.put("nop", Json::Null)
            }
            other => {
                let name = kind_name(other, self.opt.numeric);
                row.text(format!(" {name}"));
                row.put("action", name)
            }
        }
        if let Some(p) = r.attrs.u8(PROTOCOL) {
            // The kernel's own rules, and ones with no owner, need details.
            if p > 2 || self.opt.details {
                let name = self.name(Set::Protocol, p.into())?;
                row.text([b" proto ", &name[..]].concat());
                row.put("protocol", name)
            }
        }
        if let Some(d) = r.attrs.u8(CODE_POINT) {
            let mask = r.attrs.u8(CODE_POINT_MASK);
            row.text(match mask.filter(|&m| m != 0x3f) {
                Some(m) => format!(" dscp {}/{}", hex(d.into()), hex(m.into())),
                None => format!(" dscp {d}"),
            });
            row.put("dscp", d.to_string());
            if let Some(m) = mask {
                row.put("dscp_mask", hex(m.into()))
            }
        }
        Ok(())
    }
}
