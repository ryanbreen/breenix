//! ip route: ip-route(8). Attribute numbers are those of the kernel's
//! published rt-route netlink specification.
use crate::args::*;
use crate::names::Set;
use crate::out::{Json, Paint, Row};
use crate::{usage, Ip};
use bu_netcfg::kernel::{word, Attrs, Message, Request, APPEND, CREATE, DUMP, EXCLUSIVE, REPLACE};
use bu_netcfg::{invalid, Result};

pub const NEW: u16 = 24;
const DELETE: u16 = 25;
const GET: u16 = 26;
/// The size of struct rtmsg.
const HEADER: usize = 12;
pub const TO: u16 = 1;
const FROM: u16 = 2;
const INPUT: u16 = 3;
pub const DEVICE: u16 = 4;
pub const GATEWAY: u16 = 5;
pub const METRIC: u16 = 6;
pub const SOURCE: u16 = 7;
const METRICS: u16 = 8;
const MULTIPATH: u16 = 9;
const REALMS: u16 = 11;
const CACHE: u16 = 12;
const TABLE: u16 = 15;
const MARK: u16 = 16;
const VIA: u16 = 18;
const PREFERENCE: u16 = 20;
const EXPIRES: u16 = 23;
const USER: u16 = 25;

const UNSPECIFIED: u8 = 0;
const UNICAST: u8 = 1;
const MAIN: u32 = 254;
const BOOT: u8 = 3;
const HOST: u8 = 254;
const LINK_SCOPE: u8 = 253;
const NOWHERE: u8 = 255;
/// rtnetlink(7) route flags: a cached answer, the table that answered, and
/// the matching route itself.
const CLONED: u32 = 0x200;
const LOOKUP_TABLE: u32 = 0x1000;
const FIB_MATCH: u32 = 0x2000;
const ONLINK: u8 = 4;
/// The flags of a route or a next hop, in the order they print.
const FLAGS: [(u32, &str); 5] = [
    (1, "dead"),
    (4, "onlink"),
    (2, "pervasive"),
    (8, "offload"),
    (16, "linkdown"),
];
/// Where a cached answer leads, by its flag.
const CACHED: [(u32, &str); 4] = [
    (0x8000_0000, "local"),
    (0x1000_0000, "brd"),
    (0x2000_0000, "mc"),
    (0x0100_0000, "redirect"),
];
const TYPES: [&str; 11] = [
    "none",
    "unicast",
    "local",
    "broadcast",
    "anycast",
    "multicast",
    "blackhole",
    "unreachable",
    "prohibit",
    "throw",
    "nat",
];
pub fn kind_name(kind: u8, numeric: bool) -> String {
    match TYPES.get(kind as usize).filter(|_| !numeric) {
        Some(name) => name.to_string(),
        None => kind.to_string(),
    }
}
pub fn kind_number(word: &[u8]) -> Option<u8> {
    let i = TYPES.iter().position(|t| t.as_bytes() == word);
    i.filter(|&i| i > 0).map(|i| i as u8)
}

/// How a route metric is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Plain,
    /// Milliseconds, stored in this many parts of one.
    Time(u32),
}
const LOCK: u16 = 1;
const FEATURES: u16 = 12;
const CONTROL: u16 = 16;
const METRIC_NAMES: [(u16, &str, &str, Unit); 16] = [
    (2, "mtu", "mtu", Unit::Plain),
    (3, "window", "window", Unit::Plain),
    (4, "rtt", "rtt", Unit::Time(8)),
    (5, "rttvar", "rttvar", Unit::Time(4)),
    (6, "ssthresh", "ssthresh", Unit::Plain),
    (7, "cwnd", "cwnd", Unit::Plain),
    (8, "advmss", "advmss", Unit::Plain),
    (9, "reordering", "reordering", Unit::Plain),
    (10, "hoplimit", "hoplimit", Unit::Plain),
    (11, "initcwnd", "initcwnd", Unit::Plain),
    (FEATURES, "features", "features", Unit::Plain),
    (13, "rto_min", "rto_min", Unit::Time(1)),
    (14, "initrwnd", "initrwnd", Unit::Plain),
    (15, "quickack", "quickack", Unit::Plain),
    (CONTROL, "congctl", "congestion", Unit::Plain),
    (17, "fastopen_no_cookie", "fastopen_no_cookie", Unit::Plain),
];

const REALM: &str = "\"realm\" value is invalid\n";

struct Route<'a> {
    family: u8,
    to_len: u8,
    from_len: u8,
    tos: u8,
    table: u32,
    protocol: u8,
    scope: u8,
    kind: u8,
    flags: u32,
    attrs: Attrs<'a>,
}
impl<'a> Route<'a> {
    fn parse(m: &'a Message) -> Result<Self> {
        let b = &m.body;
        if m.kind != NEW && m.kind != DELETE || b.len() < HEADER {
            return Err(invalid());
        }
        let attrs = Attrs::parse(&b[HEADER..])?;
        Ok(Self {
            family: b[0],
            to_len: b[1],
            from_len: b[2],
            tos: b[3],
            table: attrs.u32(TABLE).unwrap_or(b[4].into()),
            protocol: b[5],
            scope: b[6],
            kind: b[7],
            flags: word(b, 8).ok_or_else(invalid)?,
            attrs,
        })
    }
    fn hops(&self) -> Result<Vec<Hop<'a>>> {
        let mut data = self.attrs.get(MULTIPATH).unwrap_or_default();
        let mut list = vec![];
        // struct rtnexthop: length, flags, hops, and interface.
        while data.len() >= 8 {
            let length = u16::from_ne_bytes([data[0], data[1]]) as usize;
            if length < 8 || length > data.len() {
                return Err(invalid());
            }
            list.push(Hop {
                flags: data[2],
                weight: u32::from(data[3]) + 1,
                device: word(data, 4).ok_or_else(invalid)?,
                attrs: Attrs::parse(&data[8..length])?,
            });
            data = &data[length.next_multiple_of(4).min(data.len())..];
        }
        Ok(list)
    }
    /// The destination's address, all zeros for a default route.
    fn to(&self) -> &'a [u8] {
        self.attrs.get(TO).unwrap_or(if self.family == INET6 {
            &[0; 16]
        } else {
            &[0; 4]
        })
    }
}
struct Hop<'a> {
    flags: u8,
    weight: u32,
    device: u32,
    attrs: Attrs<'a>,
}
/// A gateway's address: RTA_GATEWAY, or RTA_VIA after its family.
fn gateway<'a>(attrs: &Attrs<'a>) -> Option<&'a [u8]> {
    attrs.get(GATEWAY).or_else(|| attrs.get(VIA)?.get(2..))
}

/// Which routes a list or a flush takes. A row leaves out a field that the
/// filter fixes.
#[derive(Default)]
struct Wanted {
    family: u8,
    /// None for every table.
    table: Option<u32>,
    root: Option<Prefix>,
    within: Option<Prefix>,
    /// The same two for the source prefix that a route is for.
    from_root: Option<Prefix>,
    from_within: Option<Prefix>,
    protocol: Option<u8>,
    kind: Option<u8>,
    scope: Option<u8>,
    tos: Option<u8>,
    metric: Option<u32>,
    via: Option<Prefix>,
    source: Option<Prefix>,
    device: Option<u32>,
    input: Option<u32>,
    /// Realms, and the bits of them that must agree.
    realms: Option<(u32, u32)>,
    /// The cached routes, in place of the ones they came from.
    cached: bool,
}
/// The length of an address alone, for `inside`: longer than any prefix.
const WHOLE: u8 = u8::MAX;
/// Whether a route's prefix, of a family and a length, lies within a filter's.
/// A prefix of no length has no attribute.
fn inside(p: &Option<Prefix>, family: u8, len: u8, bytes: Option<&[u8]>) -> bool {
    p.as_ref().is_none_or(|p| {
        p.suits(family) && (p.len == 0 || len >= p.len && bytes.is_some_and(|b| p.contains(b)))
    })
}
/// Whether a route's prefix holds a filter's.
fn around(p: &Option<Prefix>, family: u8, len: u8, bytes: Option<&[u8]>) -> bool {
    p.as_ref().is_none_or(|p| {
        p.suits(family)
            && (p.every
                || len == 0
                || len <= p.len && bytes.is_some_and(|b| same(&p.bytes, b, len)))
    })
}
/// Whether a filter names one address, so that a row need not repeat it.
fn fixed(p: &Option<Prefix>) -> bool {
    p.as_ref()
        .is_some_and(|p| p.family != 0 && usize::from(p.len) == p.bytes.len() * 8)
}
impl Wanted {
    fn passes(&self, r: &Route) -> Result<bool> {
        let hops = r.hops()?;
        let (to, from) = (r.attrs.get(TO), r.attrs.get(FROM));
        // The route's own gateway. Those of its next hops don't count: a flush
        // would delete the other hops too. A route without one counts as one
        // of its own family.
        let via = gateway(&r.attrs);
        let via_family = match via.map(<[u8]>::len) {
            Some(4) => INET,
            Some(_) => INET6,
            None => r.family,
        };
        Ok(matches!(r.family, INET | INET6)
            && (self.family == 0 || self.family == r.family)
            && self.cached == (r.flags & CLONED != 0)
            && self.table.is_none_or(|t| t == r.table)
            && inside(&self.root, r.family, r.to_len, to)
            && around(&self.within, r.family, r.to_len, to)
            && inside(&self.from_root, r.family, r.from_len, from)
            && around(&self.from_within, r.family, r.from_len, from)
            && self.protocol.is_none_or(|p| p == r.protocol)
            && self.kind.is_none_or(|k| k == r.kind)
            && self.scope.is_none_or(|s| s == r.scope)
            && self.tos.is_none_or(|t| t == r.tos)
            && self
                .metric
                .is_none_or(|m| r.attrs.u32(METRIC).unwrap_or(0) == m)
            && inside(&self.via, via_family, WHOLE, via)
            && inside(&self.source, r.family, WHOLE, r.attrs.get(SOURCE))
            && self.device.is_none_or(|d| {
                r.attrs.u32(DEVICE) == Some(d) || hops.iter().any(|h| h.device == d)
            })
            && self.input.is_none_or(|d| r.attrs.u32(INPUT) == Some(d))
            && self
                .realms
                .is_none_or(|(n, mask)| r.attrs.u32(REALMS).unwrap_or(0) & mask == n))
    }
}

impl Ip<'_> {
    pub fn route(&mut self, mut words: Words) -> Result<()> {
        let command = words.next().unwrap_or(b"show");
        let is = |full: &str| !command.is_empty() && full.as_bytes().starts_with(command);
        if is("add") {
            self.route_change(NEW, CREATE | EXCLUSIVE, words)
        } else if is("append") {
            self.route_change(NEW, CREATE | APPEND, words)
        } else if is("prepend") {
            self.route_change(NEW, CREATE, words)
        } else if is("change") || command == b"chg" {
            self.route_change(NEW, REPLACE, words)
        } else if command == b"replace" {
            self.route_change(NEW, CREATE | REPLACE, words)
        } else if is("delete") {
            self.route_change(DELETE, 0, words)
        } else if is("list") || is("show") || matches!(command, b"lst" | b"ls") {
            self.route_show(words)
        } else if is("get") {
            self.route_get(words)
        } else if is("flush") {
            self.route_flush(words)
        } else if is("help") {
            Err(usage())
        } else {
            Err(unknown(command, "route"))
        }
    }

    fn route_family(&self) -> u8 {
        match self.opt.family {
            f @ (INET | INET6) => f,
            _ => 0,
        }
    }
    fn table(&mut self, word: &[u8]) -> Result<u32> {
        self.numbered(Set::Table, word, "table id value is invalid\n")
    }
    /// Realms, 16 bits each with FROM above TO, and the bits that a filter
    /// compares: FROM/TO, FROM/ for any TO, or TO alone. A number alone that
    /// is too great for one realm holds both.
    pub fn realms(&mut self, word: &[u8], why: &str) -> Result<(u32, u32)> {
        let mut one = |part: &[u8], most: u32| {
            let n = self.numbered(Set::Realm, part, "").ok();
            n.filter(|&n| n <= most).ok_or_else(|| wrong(word, why))
        };
        let Some(i) = word.iter().position(|&b| b == b'/') else {
            let n = one(word, u32::MAX)?;
            return Ok((n, if n > 0xffff { u32::MAX } else { 0xffff }));
        };
        let from = one(&word[..i], 0xffff)? << 16;
        Ok(match &word[i + 1..] {
            b"" => (from, 0xffff_0000),
            to => (from | one(to, 0xffff)?, u32::MAX),
        })
    }
    fn route_filter(&mut self, words: &mut Words) -> Result<Wanted> {
        let family = self.route_family();
        let mut wanted = Wanted {
            family,
            table: Some(MAIN),
            ..Wanted::default()
        };
        while let Some(key) = words.next() {
            match key {
                b"table" => {
                    let word = words.value()?;
                    if word == b"cache" {
                        wanted.cached = true;
                        continue;
                    }
                    wanted.table = match word {
                        b"all" => None,
                        _ => Some(self.table(word)?).filter(|&t| t != 0),
                    }
                }
                b"cache" | b"cached" | b"cloned" => wanted.cached = true,
                b"proto" | b"protocol" => {
                    let word = words.value()?;
                    let why = "invalid \"protocol\"\n";
                    wanted.protocol = match word {
                        b"all" => None,
                        _ => Some(self.byte(Set::Protocol, word, why)?),
                    }
                }
                b"scope" => {
                    let word = words.value()?;
                    wanted.scope = match word {
                        b"all" => None,
                        _ => Some(self.byte(Set::Scope, word, "invalid \"scope\"\n")?),
                    }
                }
                b"type" => {
                    let word = words.value()?;
                    let kind = kind_number(word).or_else(|| u8::try_from(number(word)?).ok());
                    let why = "node type value is invalid\n";
                    wanted.kind = Some(kind.ok_or_else(|| wrong(word, why))?)
                }
                b"tos" | b"dsfield" => {
                    let word = words.value()?;
                    wanted.tos = Some(self.byte(Set::Field, word, "TOS value is invalid\n")?)
                }
                b"metric" | b"priority" | b"preference" => {
                    wanted.metric = Some(words.number("\"metric\" value is invalid\n")?)
                }
                b"dev" | b"oif" => wanted.device = Some(self.index(words.value()?)?),
                b"iif" => wanted.input = Some(self.index(words.value()?)?),
                b"via" => {
                    let word = words.value()?;
                    wanted.via = Some(match word {
                        b"inet" => Prefix::parse(words.value()?, INET)?,
                        b"inet6" => Prefix::parse(words.value()?, INET6)?,
                        _ => Prefix::parse(word, family)?,
                    })
                }
                b"src" => wanted.source = Some(Prefix::parse(words.value()?, family)?),
                b"realms" | b"realm" => {
                    wanted.realms = Some(self.realms(words.value()?, "invalid realms\n")?)
                }
                b"from" => {
                    let mut word = words.value()?;
                    let how = matches!(word, b"root" | b"match" | b"exact").then_some(word);
                    if how.is_some() {
                        word = words.value()?
                    }
                    let p = Prefix::parse(word, family)?;
                    if how != Some(b"match") {
                        wanted.from_root = Some(p.clone())
                    }
                    if how != Some(b"root") {
                        wanted.from_within = Some(p)
                    }
                }
                b"help" => return Err(usage()),
                _ => {
                    let mut word = if key == b"to" { words.value()? } else { key };
                    let how = matches!(word, b"root" | b"match" | b"exact").then_some(word);
                    if how.is_some() {
                        word = words.value()?
                    }
                    let p = Prefix::parse(word, family)?;
                    match how {
                        Some(b"root") => wanted.root = Some(p),
                        Some(b"match") => wanted.within = Some(p),
                        _ => {
                            wanted.root = Some(p.clone());
                            wanted.within = Some(p)
                        }
                    }
                }
            }
        }
        // Only `table all` covers both families. A list without one is IPv4.
        if wanted.family == 0 && wanted.table.is_some() {
            wanted.family = INET
        }
        Ok(wanted)
    }
    fn routes(&mut self, wanted: &Wanted) -> Result<Vec<Message>> {
        let list = if self.net.netlink() {
            self.learn()?;
            let mut header = [0; HEADER];
            header[0] = wanted.family;
            if wanted.cached {
                header[8..].copy_from_slice(&CLONED.to_ne_bytes())
            }
            let mut r = Request::new(GET, DUMP, &header);
            if let Some(t) = wanted.table {
                r.u32(TABLE, t);
            }
            self.ask(r)?
        } else {
            self.fallback_routes()?
        };
        let mut kept = vec![];
        for m in list {
            if m.kind == NEW && wanted.passes(&Route::parse(&m)?)? {
                kept.push(m)
            }
        }
        Ok(kept)
    }
    fn route_show(&mut self, mut words: Words) -> Result<()> {
        let wanted = self.route_filter(&mut words)?;
        for m in self.routes(&wanted)? {
            self.route_row(&m, &wanted)?
        }
        self.out.close(self.w)
    }
    fn route_flush(&mut self, mut words: Words) -> Result<()> {
        if words.0.is_empty() {
            return Err(say(&[b"\"ip route flush\" requires arguments."], 1));
        }
        let wanted = self.route_filter(&mut words)?;
        if !self.net.netlink() {
            return Err(unsupported());
        }
        if wanted.cached && wanted.family != INET6 {
            // The kernel empties the whole IPv4 cache, or none of it.
            self.net.flush_route_cache()?;
            if self.opt.stats > 0 {
                writeln!(self.w, "*** IPv4 routing cache is flushed.")?
            }
            if wanted.family == INET {
                return Ok(());
            }
        }
        self.flush("entries", |ip, first| {
            let mut list = vec![];
            for m in ip.routes(&wanted)? {
                if first && ip.opt.stats > 1 {
                    ip.route_row(&m, &wanted)?
                }
                // The kernel deletes the route it described.
                let mut r = Request::new(DELETE, 0, &m.body[..HEADER]);
                r.raw(&m.body[HEADER..]);
                list.push(r)
            }
            Ok(list)
        })
    }

    fn route_echo(&mut self, m: &Message) -> Result<()> {
        self.route_row(m, &Wanted::default())
    }
    fn route_row(&mut self, m: &Message, wanted: &Wanted) -> Result<()> {
        let r = Route::parse(m)?;
        let mut row = self.out.row();
        let details = self.opt.details;
        let cached = r.flags & CLONED != 0;
        if m.kind == DELETE {
            row.put("deleted", Json::True);
            row.text("Deleted ")
        }
        if details || r.kind != UNICAST {
            let kind = kind_name(r.kind, self.opt.numeric);
            row.text(format!("{kind} "));
            row.put("type", kind)
        }
        let most = r.to().len() as u8 * 8;
        if r.attrs.get(TO).is_none() || r.to_len == 0 {
            row.text("default ");
            row.put("dst", "default")
        } else {
            self.route_prefix(&mut row, "dst", r.to(), r.to_len, most)
        }
        if let Some(from) = r.attrs.get(FROM) {
            row.text("from ");
            let len = if r.from_len == 0 { most } else { r.from_len };
            self.route_prefix(&mut row, "from", from, len, most)
        } else if r.from_len != 0 {
            row.text(format!("from 0/{} ", r.from_len));
            row.put("from", format!("0/{}", r.from_len))
        }
        if r.tos != 0 && wanted.tos.is_none() {
            let name = self.names.name(self.net, Set::Field, r.tos.into())?;
            let name = name.unwrap_or_else(|| format!("{:#04x}", r.tos).into());
            row.word("tos", "tos", &name)
        }
        // A filter leaves out no gateway of another family than the route's.
        if r.attrs.get(GATEWAY).is_none() || !fixed(&wanted.via) {
            self.route_gateway(&mut row, &r.attrs)
        }
        if let Some(d) = r.attrs.u32(DEVICE).filter(|_| wanted.device.is_none()) {
            let name = self.link_name(d)?;
            row.text("dev ");
            row.paint(Some(Paint::Name), [&name[..], b" "].concat());
            row.put("dev", name)
        }
        let main = r.table == 0 || r.table == MAIN && !details;
        if !main && wanted.table.is_none() {
            let name = self.name(Set::Table, r.table)?;
            row.word("table", "table", &name)
        }
        if !cached {
            if (r.protocol != BOOT || details) && wanted.protocol.is_none() {
                let name = self.name(Set::Protocol, r.protocol.into())?;
                row.word("protocol", "proto", &name)
            }
            if (r.scope != 0 || details) && wanted.scope.is_none() {
                let name = self.name(Set::Scope, r.scope.into())?;
                row.word("scope", "scope", &name)
            }
        }
        if let Some(s) = r.attrs.get(SOURCE).filter(|_| !fixed(&wanted.source)) {
            // -resolve leaves the source as it is.
            let text = bu_inet::presentation(address(s).ok_or_else(invalid)?).to_string();
            row.text("src ");
            row.paint(Self::paint(s), format!("{text} "));
            row.put("prefsrc", text)
        }
        if let Some(m) = r.attrs.u32(METRIC).filter(|_| wanted.metric.is_none()) {
            row.number("metric", "metric", m)
        }
        let flags = flag_list(&mut row, r.flags);
        row.put("flags", flags);
        if let Some(m) = r.attrs.u32(MARK).filter(|&m| m != 0) {
            if m >= 16 {
                row.text(format!("mark {m:#x} "))
            } else {
                row.text(format!("mark {m} "))
            }
            row.put("mark", m)
        }
        if let Some(u) = r.attrs.u32(USER) {
            row.number("uid", "uid", u)
        }
        // Only an IPv4 row says that it comes from the cache.
        if cached && r.family == INET {
            let list: Vec<_> = CACHED
                .iter()
                .filter(|c| r.flags & c.0 != 0)
                .map(|c| c.1)
                .collect();
            row.text("\n    cache ");
            if !list.is_empty() {
                row.text(format!("<{}> ", list.join(",")))
            }
            row.put("cache", Json::words(list))
        }
        if wanted.realms.is_none_or(|(_, mask)| mask != u32::MAX) {
            self.route_realms(&mut row, &r.attrs)?;
        }
        // struct rta_cacheinfo holds the time left in hundredths of a second.
        let expires = r.attrs.get(CACHE).and_then(|c| word(c, 8));
        if let Some(t) = expires.filter(|&t| t != 0) {
            let seconds = t as i32 / 100;
            row.text(format!("expires {seconds}sec "));
            row.put("expires", seconds.max(0) as u32)
        }
        if self.opt.stats > 0 {
            // Its first two fields: the users, and the time since the last use.
            let used = r.attrs.get(CACHE).and_then(|c| word(c, 0).zip(word(c, 4)));
            let (users, age) = used.unwrap_or_default();
            if users != 0 {
                row.number("users", "users", users)
            }
            if age != 0 {
                row.text(format!("age {}sec ", age / 100));
                row.put("age", age / 100)
            }
        }
        if let Some(data) = r.attrs.get(METRICS) {
            metrics(&mut row, &Attrs::parse(data)?)
        }
        if let Some(i) = r.attrs.u32(INPUT) {
            let name = self.link_name(i)?;
            row.word("iif", "iif", &name)
        }
        if let Some(p) = r.attrs.u8(PREFERENCE) {
            // RFC 4191, section 2.1.
            let name = match p {
                0 => "medium".into(),
                1 => "high".into(),
                3 => "low".into(),
                n => n.to_string(),
            };
            row.text(format!("pref {name}"));
            row.put("pref", name)
        }
        let mut hops = vec![];
        for h in r.hops()? {
            let mut own = self.out.row();
            own.text("\n\tnexthop ");
            self.route_gateway(&mut own, &h.attrs);
            self.route_realms(&mut own, &h.attrs)?;
            let name = self.link_name(h.device)?;
            own.word("dev", "dev", &name);
            own.number("weight", "weight", h.weight);
            let flags = flag_list(&mut own, h.flags.into());
            own.put("flags", flags);
            row.text(own.text);
            hops.push(Json::Object(own.json))
        }
        if !hops.is_empty() {
            row.put("nexthops", Json::Array(hops))
        }
        self.out.emit(self.w, row)
    }
    fn route_prefix(&mut self, row: &mut Row, key: &'static str, bytes: &[u8], len: u8, most: u8) {
        let text = if len == most {
            self.address_text(bytes)
        } else {
            let address = crate::args::address(bytes).map(|a| bu_inet::presentation(a).to_string());
            format!("{}/{len}", address.unwrap_or_default()).into()
        };
        row.paint(Self::paint(bytes), [&text[..], b" "].concat());
        row.put(key, text)
    }
    fn route_gateway(&mut self, row: &mut Row, attrs: &Attrs) {
        let Some(bytes) = gateway(attrs) else { return };
        let text = self.address_text(bytes);
        row.text("via ");
        if attrs.get(GATEWAY).is_none() {
            let family = if bytes.len() == 4 { "inet" } else { "inet6" };
            row.text(format!("{family} "));
            let host = Json::Str(text.clone());
            row.put(
                "via",
                Json::Object(vec![("family", family.into()), ("host", host)]),
            )
        } else {
            row.put("gateway", text.clone())
        }
        row.paint(Self::paint(bytes), [&text[..], b" "].concat())
    }
    fn route_realms(&mut self, row: &mut Row, attrs: &Attrs) -> Result<()> {
        let Some(n) = attrs.u32(REALMS) else {
            return Ok(());
        };
        let mut json = vec![];
        if n >> 16 != 0 {
            let from = self.name(Set::Realm, n >> 16)?;
            row.text("realms ");
            row.text(&from);
            row.text("/");
            json.push(("from", from.into()))
        } else {
            row.text("realm ")
        }
        let to = self.name(Set::Realm, n & 0xffff)?;
        row.text(&to);
        row.text(" ");
        json.push(("to", to.into()));
        row.put("flow", Json::Object(json));
        Ok(())
    }

    fn route_get(&mut self, mut words: Words) -> Result<()> {
        let family = self.route_family();
        let (mut to, mut from) = (None, None);
        let (mut input, mut output) = (None, None);
        let (mut mark, mut uid, mut protocol) = (None, None, None);
        let (mut sport, mut dport) = (None, None);
        let (mut tos, mut flags, mut connected) = (0, LOOKUP_TABLE, false);
        let port = |words: &mut Words, name: &str| -> Result<[u8; 2]> {
            let word = words.value()?;
            let n = number(word).and_then(|n| u16::try_from(n).ok());
            Ok(
                n.ok_or_else(|| wrong(word, &format!("invalid \"{name}\"\n")))?
                    .to_be_bytes(),
            )
        };
        while let Some(key) = words.next() {
            match key {
                b"from" => from = Some(Prefix::parse(words.value()?, family)?),
                b"iif" => input = Some(self.index(words.value()?)?),
                b"oif" | b"dev" => output = Some(self.index(words.value()?)?),
                b"mark" => mark = Some(words.number("invalid \"mark\"\n")?),
                b"uid" => uid = Some(words.number("invalid UID\n")?),
                b"tos" | b"dsfield" => {
                    let word = words.value()?;
                    tos = self.byte(Set::Field, word, "TOS value is invalid\n")?
                }
                b"ipproto" => {
                    let word = words.value()?;
                    let n =
                        transport(word).ok_or_else(|| wrong(word, "Invalid \"ipproto\" value\n"));
                    protocol = Some(n?)
                }
                b"sport" => sport = Some(port(&mut words, "sport")?),
                b"dport" => dport = Some(port(&mut words, "dport")?),
                b"fibmatch" => flags |= FIB_MATCH,
                b"connected" => connected = true,
                b"notify" => flags |= 0x100,
                b"help" => return Err(usage()),
                _ => {
                    let word = if key == b"to" { words.value()? } else { key };
                    to = Some(Prefix::parse(word, family)?)
                }
            }
        }
        let to = to.ok_or_else(|| say(&[b"need at least a destination address"], 1))?;
        if !self.net.netlink() {
            return Err(unsupported());
        }
        // The kernel takes this flag for IPv4 alone, and names the table of an
        // IPv6 answer without it.
        if to.family == INET6 {
            flags &= !LOOKUP_TABLE
        }
        let from_len = from.as_ref().map_or(0, |f| f.len);
        let mut header = vec![to.family, to.len, from_len, tos, 0, 0, 0, 0];
        header.extend(flags.to_ne_bytes());
        let mut r = Request::new(GET, 0, &header);
        r.attr(TO, &to.bytes);
        if let Some(f) = &from {
            r.attr(FROM, &f.bytes);
        }
        for (attr, value) in [(INPUT, input), (DEVICE, output), (MARK, mark), (USER, uid)] {
            if let Some(n) = value {
                r.u32(attr, n);
            }
        }
        if let Some(p) = protocol {
            r.attr(27, &[p]);
        }
        for (attr, value) in [(28, sport), (29, dport)] {
            if let Some(p) = value {
                r.attr(attr, &p);
            }
        }
        let mut answers = self.ask(r.clone())?;
        if let Some(source) = answers.first().filter(|_| connected && from.is_none()) {
            // Look again from the address the first answer prefers.
            if let Some(s) = Route::parse(source)?.attrs.get(SOURCE) {
                r.header()[2] = s.len() as u8 * 8;
                r.attr(FROM, s);
                answers.extend(self.ask(r)?)
            }
        }
        for m in answers {
            self.route_echo(&m)?
        }
        self.out.close(self.w)
    }

    fn route_change(&mut self, kind: u16, flags: u16, mut words: Words) -> Result<()> {
        if words.0.is_empty() {
            return Err(usage());
        }
        let mut c = Change::default();
        c.read(self, &mut words)?;
        let to = match c.to.take() {
            Some(p) => p,
            None => return Err(usage()),
        };
        let family = [Some(to.family), c.via.as_ref().map(|v| v.family)]
            .into_iter()
            .chain([
                Some(self.route_family()),
                c.hops
                    .first()
                    .and_then(|h| h.via.as_ref())
                    .map(|v| v.family),
            ])
            .flatten()
            .find(|&f| f != 0)
            .unwrap_or(INET);
        let bytes = if to.len == 0 && family == INET6 {
            vec![0; 16]
        } else {
            to.bytes
        };
        let to = Prefix {
            family,
            bytes,
            ..to
        };
        if !self.net.netlink() {
            let plain =
                matches!((kind, flags), (NEW, f) if f == CREATE | EXCLUSIVE) || kind == DELETE;
            if !plain || !c.simple() {
                return Err(unsupported());
            }
            return self.fallback_route(kind == NEW, &to, c.via.as_ref(), c.dev, c.metric);
        }
        let index = c.dev.map(|d| self.index(d)).transpose()?;
        let table = c.table.unwrap_or(MAIN);
        let node = c
            .kind
            .unwrap_or(if kind == NEW { UNICAST } else { UNSPECIFIED });
        let scope = c.scope.unwrap_or(match node {
            _ if family == INET6 => 0,
            _ if kind == DELETE => NOWHERE,
            2 | 10 => HOST,
            3..=5 => LINK_SCOPE,
            // A route with no gateway reaches its own link.
            UNSPECIFIED | UNICAST if c.via.is_none() && c.hops.is_empty() => LINK_SCOPE,
            _ => 0,
        });
        let header = [
            family,
            to.len,
            c.from.as_ref().map_or(0, |f| f.len),
            c.tos,
            u8::try_from(table).unwrap_or(0),
            c.protocol.unwrap_or(if kind == NEW { BOOT } else { 0 }),
            scope,
            node,
            c.flags,
            0,
            0,
            0,
        ];
        let mut r = Request::new(kind, flags, &header);
        if to.len != 0 {
            r.attr(TO, &to.bytes);
        }
        if let Some(f) = c.from.as_ref().filter(|f| f.len != 0) {
            r.attr(FROM, &f.bytes);
        }
        if table > 255 {
            r.u32(TABLE, table);
        }
        if let Some(v) = &c.via {
            via(&mut r, v, family);
        }
        if let Some(i) = index {
            r.u32(DEVICE, i);
        }
        if let Some(s) = &c.source {
            r.attr(SOURCE, &s.bytes);
        }
        for (attr, value) in [(METRIC, c.metric), (REALMS, c.realms), (EXPIRES, c.expires)] {
            if let Some(n) = value {
                r.u32(attr, n);
            }
        }
        if let Some(p) = c.preference {
            r.attr(PREFERENCE, &[p]);
        }
        if !c.metrics.is_empty() {
            r.nest(METRICS, false, |r| {
                if c.lock != 0 {
                    r.u32(LOCK, c.lock);
                }
                for (attr, value) in &c.metrics {
                    r.attr(*attr, value);
                }
            });
        }
        if !c.hops.is_empty() {
            let mut data = vec![];
            for h in &c.hops {
                let device = h.dev.map(|d| self.index(d)).transpose()?.unwrap_or(0);
                let mut own = Request::new(0, 0, &[]);
                if let Some(v) = &h.via {
                    via(&mut own, v, family);
                }
                if let Some(f) = h.realms {
                    own.u32(REALMS, f);
                }
                let attrs = own.message().body;
                data.extend((attrs.len() as u16 + 8).to_ne_bytes());
                data.extend([h.flags, h.weight]);
                data.extend(device.to_ne_bytes());
                data.extend(attrs)
            }
            r.attr(MULTIPATH, &data);
        }
        self.change(r, Self::route_echo)
    }
}
/// A gateway, of the route's own family or of another.
fn via(r: &mut Request, gateway: &Prefix, family: u8) {
    if gateway.family == family {
        r.attr(GATEWAY, &gateway.bytes);
    } else {
        let kind = u16::from(gateway.family).to_ne_bytes();
        r.attr(VIA, &[&kind[..], &gateway.bytes].concat());
    }
}
fn flag_list(row: &mut Row, flags: u32) -> Json {
    let list: Vec<_> = FLAGS
        .iter()
        .filter(|f| flags & f.0 != 0)
        .map(|f| f.1)
        .collect();
    for name in &list {
        row.text(format!("{name} "))
    }
    Json::words(list)
}
/// A transport protocol by its protocols(5) name or its number.
pub fn transport(word: &[u8]) -> Option<u8> {
    Some(match word {
        b"icmp" => 1,
        b"tcp" => 6,
        b"udp" => 17,
        b"ipv6-icmp" => 58,
        b"sctp" => 132,
        _ => u8::try_from(number(word)?).ok()?,
    })
}

fn metrics(row: &mut Row, attrs: &Attrs) {
    let lock = attrs.u32(LOCK).unwrap_or(0);
    let mut json = vec![];
    for (attr, name, key, unit) in METRIC_NAMES {
        let Some(value) = attrs.get(attr) else {
            continue;
        };
        row.text(format!("{name} "));
        if lock & (1 << attr) != 0 {
            row.text("lock ")
        }
        let n = word(value, 0).unwrap_or(0);
        if attr == CONTROL {
            let name = attrs.text(attr).unwrap_or_default();
            row.text(name);
            json.push((key, name.into()))
        } else if attr == FEATURES {
            if n & 1 != 0 {
                row.text("ecn");
                json.push(("ecn", Json::Null))
            }
            if n & !1 != 0 {
                row.text(format!(
                    "{}{:#x}",
                    if n & 1 != 0 { " " } else { "" },
                    n & !1
                ));
                json.push((key, format!("{:#x}", n & !1).into()))
            }
        } else if let Unit::Time(parts) = unit {
            let whole = n / parts;
            let text = if n % parts == 0 {
                format!("{whole}ms")
            } else {
                format!("{}ms", f64::from(n) / f64::from(parts))
            };
            row.text(text);
            json.push((key, whole.into()))
        } else {
            row.text(n.to_string());
            json.push((key, n.into()))
        }
        row.text(" ")
    }
    row.put("metrics", Json::Array(vec![Json::Object(json)]))
}

/// One next hop of a multipath route.
#[derive(Default)]
struct NextHop<'a> {
    via: Option<Prefix>,
    dev: Option<&'a [u8]>,
    weight: u8,
    flags: u8,
    realms: Option<u32>,
}
/// What a route command's arguments ask for.
#[derive(Default)]
struct Change<'a> {
    to: Option<Prefix>,
    from: Option<Prefix>,
    via: Option<Prefix>,
    source: Option<Prefix>,
    dev: Option<&'a [u8]>,
    kind: Option<u8>,
    table: Option<u32>,
    protocol: Option<u8>,
    scope: Option<u8>,
    tos: u8,
    metric: Option<u32>,
    realms: Option<u32>,
    expires: Option<u32>,
    preference: Option<u8>,
    flags: u8,
    lock: u32,
    metrics: Vec<(u16, Vec<u8>)>,
    hops: Vec<NextHop<'a>>,
}
impl<'a> Change<'a> {
    /// Whether an rtentry ioctl can say it all.
    fn simple(&self) -> bool {
        self.from.is_none()
            && self.source.is_none()
            && self.kind.is_none_or(|k| k == UNICAST)
            && self.table.is_none_or(|t| t == MAIN)
            && self.protocol.is_none()
            && self.scope.is_none()
            && self.tos == 0
            && self.realms.is_none()
            && self.expires.is_none()
            && self.preference.is_none()
            && self.flags == 0
            && self.metrics.is_empty()
            && self.hops.is_empty()
    }
    /// `via [FAMILY] ADDRESS`.
    fn gateway(words: &mut Words, family: u8) -> Result<Prefix> {
        let word = words.value()?;
        match word {
            b"inet" => Prefix::address(words.value()?, INET),
            b"inet6" => Prefix::address(words.value()?, INET6),
            _ => Prefix::address(word, family),
        }
    }
    fn read(&mut self, ip: &mut Ip, words: &mut Words<'a>) -> Result<()> {
        let family = ip.route_family();
        while let Some(key) = words.next() {
            if let Some(&(attr, name, _, unit)) =
                METRIC_NAMES.iter().find(|m| m.1.as_bytes() == key)
            {
                self.metric(attr, name, unit, words)?;
                continue;
            }
            match key {
                b"via" => {
                    // The destination, when it came first, settles the family.
                    let known = self.to.as_ref().map_or(0, |p| p.family);
                    self.via = Some(Self::gateway(words, family.max(known))?)
                }
                b"src" => self.source = Some(Prefix::address(words.value()?, family)?),
                b"from" => self.from = Some(Prefix::parse(words.value()?, family)?),
                b"dev" | b"oif" => self.dev = Some(words.value()?),
                b"table" => self.table = Some(ip.table(words.value()?)?),
                b"proto" | b"protocol" => {
                    let word = words.value()?;
                    let why = "\"protocol\" value is invalid\n";
                    self.protocol = Some(ip.byte(Set::Protocol, word, why)?)
                }
                b"scope" => {
                    let word = words.value()?;
                    let why = "invalid \"scope\" value\n";
                    self.scope = Some(ip.byte(Set::Scope, word, why)?)
                }
                b"tos" | b"dsfield" => {
                    let word = words.value()?;
                    let why = "\"tos\" value is invalid\n";
                    self.tos = ip.byte(Set::Field, word, why)?
                }
                b"metric" | b"priority" | b"preference" => {
                    self.metric = Some(words.number("\"metric\" value is invalid\n")?)
                }
                b"realms" | b"realm" => self.realms = Some(ip.realms(words.value()?, REALM)?.0),
                b"expires" => self.expires = Some(words.number("\"expires\" value is invalid\n")?),
                b"pref" => {
                    let word = words.value()?;
                    self.preference = Some(match word {
                        b"low" => 3,
                        b"medium" => 0,
                        b"high" => 1,
                        _ => return Err(wrong(word, "\"pref\" value is invalid\n")),
                    })
                }
                b"onlink" => self.flags |= ONLINK,
                b"nexthop" => {
                    // Next hops end the command.
                    let mut hop = Some(NextHop::default());
                    while let Some(mut h) = hop.take() {
                        while let Some(key) = words.next() {
                            match key {
                                b"via" => h.via = Some(Self::gateway(words, family)?),
                                b"dev" => h.dev = Some(words.value()?),
                                b"weight" => {
                                    let word = words.value()?;
                                    let n = number(word).filter(|n| (1..=256).contains(n));
                                    let why = "\"weight\" is invalid\n";
                                    h.weight = (n.ok_or_else(|| wrong(word, why))? - 1) as u8
                                }
                                b"onlink" => h.flags |= ONLINK,
                                b"realms" | b"realm" => {
                                    h.realms = Some(ip.realms(words.value()?, REALM)?.0)
                                }
                                b"nexthop" => {
                                    hop = Some(NextHop::default());
                                    break;
                                }
                                _ => {
                                    return Err(say(
                                        &[b"Error: \"nexthop\" or end of line is expected instead of \"", key, b"\""],
                                        255,
                                    ))
                                }
                            }
                        }
                        self.hops.push(h)
                    }
                }
                _ => {
                    let mut word = if matches!(key, b"to" | b"type") {
                        words.value()?
                    } else {
                        key
                    };
                    if let Some(kind) = kind_number(word).filter(|_| self.kind.is_none()) {
                        self.kind = Some(kind);
                        if key != b"to" {
                            continue;
                        }
                        word = words.value()?
                    }
                    if self.to.is_some() {
                        return Err(garbage("to", word));
                    }
                    self.to = Some(Prefix::parse(word, family)?)
                }
            }
        }
        Ok(())
    }
    fn metric(&mut self, attr: u16, name: &str, unit: Unit, words: &mut Words<'a>) -> Result<()> {
        let mut word = words.value()?;
        if word == b"lock" {
            self.lock |= 1 << attr;
            word = words.value()?
        }
        let how = if attr == FEATURES {
            "not valid"
        } else {
            "is invalid"
        };
        let bad = || wrong(word, &format!("\"{name}\" value {how}\n"));
        let value = match unit {
            _ if attr == CONTROL => [word, b"\0"].concat(),
            _ if attr == FEATURES => {
                if word != b"ecn" {
                    return Err(bad());
                }
                1u32.to_ne_bytes().into()
            }
            Unit::Plain => number(word).ok_or_else(bad)?.to_ne_bytes().into(),
            Unit::Time(parts) => {
                let (ms, bare) = time(word).ok_or_else(bad)?;
                if attr == 13 {
                    // The kernel keeps the least timeout only when locked.
                    self.lock |= 1 << attr
                }
                let n = if bare {
                    ms
                } else {
                    ms.checked_mul(parts).ok_or_else(bad)?
                };
                n.to_ne_bytes().into()
            }
        };
        self.metrics.push((attr, value));
        Ok(())
    }
}
/// NUMBER, or NUMBER with an s or ms suffix, in milliseconds; and whether it
/// had no suffix.
fn time(word: &[u8]) -> Option<(u32, bool)> {
    let text = std::str::from_utf8(word).ok()?;
    let (digits, scale, bare) = if let Some(d) = text.strip_suffix("ms") {
        (d, 1.0, false)
    } else if let Some(d) = text.strip_suffix('s') {
        (d, 1000.0, false)
    } else {
        (text, 1.0, true)
    };
    let n: f64 = digits
        .parse()
        .ok()
        .filter(|_| digits.starts_with(|c: char| c.is_ascii_digit()))?;
    let ms = (n * scale).ceil();
    (ms <= u32::MAX.into()).then_some((ms as u32, bare))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let read = |s: &str| time(s.as_bytes());
        assert_eq!(
            (read("30ms"), read("2s"), read("7")),
            (Some((30, false)), Some((2000, false)), Some((7, true)))
        );
        assert_eq!((read("ms"), read("-1s"), read("x")), (None, None, None));
    }
}
