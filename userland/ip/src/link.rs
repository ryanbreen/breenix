//! ip link: ip-link(8). Attribute numbers are those of the kernel's published
//! rt-link netlink specification and the rust-lang libc crate.
use crate::args::*;
use crate::names::{self, Set};
use crate::out::{Json, Paint, Row};
use crate::{usage, Ip};
use bu_netcfg::kernel::{word, Attrs, Message, Netlink, Request, CREATE, DUMP, EXCLUSIVE, REPLACE};
use bu_netcfg::{invalid, Result};

pub const NEW: u16 = 16;
const DELETE: u16 = 17;
pub const GET: u16 = 18;
const NEW_PROPERTY: u16 = 108;
const DELETE_PROPERTY: u16 = 109;
/// The size of struct ifinfomsg.
pub const HEADER: usize = 16;

pub const ADDRESS: u16 = 1;
pub const BROADCAST: u16 = 2;
pub const NAME: u16 = 3;
pub const MTU: u16 = 4;
const PARENT: u16 = 5;
pub const QDISC: u16 = 6;
const MASTER: u16 = 10;
pub const QUEUE: u16 = 13;
pub const STATE: u16 = 16;
pub const MODE: u16 = 17;
const INFO: u16 = 18;
const NAMESPACE_PID: u16 = 19;
const ALIAS: u16 = 20;
pub const STATS: u16 = 23;
const FAMILIES: u16 = 26;
pub const GROUP: u16 = 27;
const NAMESPACE_FD: u16 = 28;
const MASK: u16 = 29;
const TX_QUEUES: u16 = 31;
const RX_QUEUES: u16 = 32;
const CARRIER: u16 = 33;
const PARENT_NAMESPACE: u16 = 37;
const PROTODOWN: u16 = 39;
const PROPERTIES: u16 = 52;
const OTHER_NAME: u16 = 53;
const PERMANENT: u16 = 54;
// linkinfo attributes.
const KIND: u16 = 1;
const DATA: u16 = 2;
const PORT_KIND: u16 = 4;

pub const UP: u32 = 1;
const LOOPBACK: u32 = 8;
const POINTOPOINT: u32 = 0x10;
const RUNNING: u32 = 0x40;
/// Interface flags, netdevice(7), in the order the reference prints them.
const FLAGS: [(u32, &str); 18] = [
    (LOOPBACK, "LOOPBACK"),
    (2, "BROADCAST"),
    (POINTOPOINT, "POINTOPOINT"),
    (0x1000, "MULTICAST"),
    (0x80, "NOARP"),
    (0x200, "ALLMULTI"),
    (0x100, "PROMISC"),
    (0x400, "MASTER"),
    (0x800, "SLAVE"),
    (4, "DEBUG"),
    (0x8000, "DYNAMIC"),
    (0x4000, "AUTOMEDIA"),
    (0x2000, "PORTSEL"),
    (0x20, "NOTRAILERS"),
    (UP, "UP"),
    (0x10000, "LOWER_UP"),
    (0x20000, "DORMANT"),
    (0x40000, "ECHO"),
];
const STATES: [&str; 7] = [
    "UNKNOWN",
    "NOTPRESENT",
    "DOWN",
    "LOWERLAYERDOWN",
    "TESTING",
    "DORMANT",
    "UP",
];
const MODES: [&str; 3] = ["DEFAULT", "DORMANT", "TESTING"];
const GENERATION: [&str; 4] = ["eui64", "none", "stable_secret", "random"];
/// Sizes a link reports with details: attribute, text, and JSON names.
const SIZES: [(u16, &str, &str); 9] = [
    (TX_QUEUES, "numtxqueues", "num_tx_queues"),
    (RX_QUEUES, "numrxqueues", "num_rx_queues"),
    (41, "gso_max_size", "gso_max_size"),
    (40, "gso_max_segs", "gso_max_segs"),
    (59, "tso_max_size", "tso_max_size"),
    (60, "tso_max_segs", "tso_max_segs"),
    (58, "gro_max_size", "gro_max_size"),
    (63, "gso_ipv4_max_size", "gso_ipv4_max_size"),
    (64, "gro_ipv4_max_size", "gro_ipv4_max_size"),
];
/// A VLAN's flags, by bit.
const VLAN_FLAGS: [(u32, &str, &str); 4] = [
    (1, "REORDER_HDR", "reorder_hdr"),
    (2, "GVRP", "gvrp"),
    (4, "LOOSE_BINDING", "loose_binding"),
    (8, "MVRP", "mvrp"),
];

pub fn hexadecimal(bytes: &[u8]) -> Vec<u8> {
    let list: Vec<_> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    list.join(":").into()
}

/// The fields of a link's message.
pub struct Link<'a> {
    pub kind: u16,
    pub index: u32,
    pub flags: u32,
    pub attrs: Attrs<'a>,
}
impl<'a> Link<'a> {
    pub fn parse(m: &'a Message) -> Result<Self> {
        let b = &m.body;
        if m.kind != NEW && m.kind != DELETE || b.len() < HEADER {
            return Err(invalid());
        }
        Ok(Self {
            kind: u16::from_ne_bytes([b[2], b[3]]),
            index: word(b, 4).ok_or_else(invalid)?,
            flags: word(b, 8).ok_or_else(invalid)?,
            attrs: Attrs::parse(&b[HEADER..])?,
        })
    }
    pub fn name(&self) -> &'a [u8] {
        self.attrs.text(NAME).unwrap_or_default()
    }
    pub fn master(&self) -> u32 {
        self.attrs.u32(MASTER).unwrap_or(0)
    }
    /// Keep what a list of IPv6 settings says about a link.
    pub fn shorten(&mut self) {
        let keep = [ADDRESS, NAME, MTU, PARENT, QUEUE, STATE, STATS];
        self.attrs.0.retain(|a| keep.contains(&a.0))
    }
}

/// Which links a list shows.
#[derive(Default)]
pub struct Filter {
    pub dev: Option<Vec<u8>>,
    pub up: Option<bool>,
    pub group: Option<u32>,
    pub master: Option<u32>,
    pub alone: bool,
    pub kind: Option<Vec<u8>>,
}
impl Filter {
    /// Take one of the words that `ip link show` and `ip address show` share.
    pub fn take(&mut self, ip: &mut Ip, key: &[u8], words: &mut Words) -> Result<bool> {
        match key {
            b"up" => self.up = Some(true),
            b"down" => self.up = Some(false),
            b"group" => {
                self.group =
                    Some(ip.numbered(Set::Group, words.value()?, "Invalid \"group\" value\n")?)
            }
            b"master" => self.master = Some(ip.master(words)?),
            b"nomaster" => self.alone = true,
            b"type" => self.kind = Some(words.value()?.into()),
            // No VRF device can be named: neither Breenix nor the reference
            // image's kernel has one.
            b"vrf" => return Err(wrong(words.value()?, "Not a valid VRF name\n")),
            _ => return Ok(false),
        }
        Ok(true)
    }
    /// The device, given alone or after `dev`.
    pub fn device(&mut self, key: &[u8], words: &mut Words) -> Result<()> {
        let name = if key == b"dev" { words.value()? } else { key };
        if self.dev.is_some() {
            return Err(garbage("dev", name));
        }
        self.dev = Some(name.into());
        Ok(())
    }
    fn passes(&self, l: &Link) -> bool {
        self.up.is_none_or(|up| up == (l.flags & UP != 0))
            && self.group.is_none_or(|g| l.attrs.u32(GROUP) == Some(g))
            && self.master.is_none_or(|m| l.master() == m)
            && !(self.alone && l.master() != 0)
            && self.kind.as_ref().is_none_or(|k| {
                let info = l.attrs.nest(INFO).unwrap_or_default();
                // A port's own kind is its master's with this suffix.
                let port = k
                    .strip_suffix(b"_slave")
                    .is_some_and(|k| info.text(PORT_KIND) == Some(k));
                info.text(KIND) == Some(k) || port
            })
    }
}

/// struct ifinfomsg.
fn header(family: u8, index: u32, flags: u32, change: u32) -> [u8; HEADER] {
    let mut b = [0; HEADER];
    b[0] = family;
    b[4..8].copy_from_slice(&index.to_ne_bytes());
    b[8..12].copy_from_slice(&flags.to_ne_bytes());
    b[12..].copy_from_slice(&change.to_ne_bytes());
    b
}
fn name_attribute(name: &[u8]) -> u16 {
    if name.len() < 16 {
        NAME
    } else {
        OTHER_NAME
    }
}

impl Ip<'_> {
    pub fn link(&mut self, mut words: Words) -> Result<()> {
        let command = words.next().unwrap_or(b"show");
        let is = |full: &str| !command.is_empty() && full.as_bytes().starts_with(command);
        if is("add") {
            self.link_add(CREATE | EXCLUSIVE, words)
        } else if is("set") || is("change") {
            self.link_set(words)
        } else if command == b"replace" {
            self.link_add(CREATE | REPLACE, words)
        } else if is("delete") {
            self.link_delete(words)
        } else if is("show") || is("list") || matches!(command, b"lst" | b"ls") {
            self.link_show(words)
        } else if is("property") {
            self.link_property(words)
        } else if is("help") {
            Err(usage())
        } else {
            Err(unknown(command, "link"))
        }
    }

    /// Ask for links, without their counters unless -statistics needs them.
    fn link_request(&self, flags: u16, index: u32) -> Request {
        const VF: u32 = 1;
        const SKIP_STATS: u32 = 8;
        let mut r = Request::new(GET, flags, &header(0, index, 0, 0));
        let mask = if self.opt.stats == 0 {
            VF | SKIP_STATS
        } else {
            VF
        };
        r.u32(MASK, mask);
        r
    }
    /// The link with this name or alternative name.
    pub fn find(&mut self, name: &[u8]) -> Result<Option<Message>> {
        if !self.net.netlink() {
            let found = self.fallback_links(Some(name))?.pop();
            return Ok(found);
        }
        let mut r = self.link_request(0, 0);
        r.name(name_attribute(name), name);
        let answer = self.net.ask(Netlink::Route, r)?;
        if answer
            .error
            .as_ref()
            .is_some_and(|e| matches!(e.errno, 19 | 34))
        {
            return Ok(None);
        }
        let found = answer.check()?.pop();
        if let Some(m) = &found {
            self.remember(m)?
        }
        Ok(found)
    }
    /// The index of a link that a command names.
    pub fn index(&mut self, name: &[u8]) -> Result<u32> {
        let m = self.find(name)?.ok_or_else(|| no_device(name))?;
        Ok(Link::parse(&m)?.index)
    }
    /// The index of the link that `master` names.
    pub fn master(&mut self, words: &mut Words) -> Result<u32> {
        let name = words.value()?;
        let m = self.find(name)?;
        let m = m.ok_or_else(|| wrong(name, "Device does not exist\n"))?;
        Ok(Link::parse(&m)?.index)
    }
    pub fn remember(&mut self, m: &Message) -> Result<()> {
        let l = Link::parse(m)?;
        self.links.insert(l.index, (l.name().into(), l.flags));
        Ok(())
    }
    /// A link's name and flags, by its index.
    pub fn known(&mut self, index: u32) -> Result<(Vec<u8>, Option<u32>)> {
        if !self.links.contains_key(&index) && self.net.netlink() {
            let r = self.link_request(0, index);
            for m in self.net.ask(Netlink::Route, r)?.messages {
                self.remember(&m)?
            }
        }
        Ok(match self.links.get(&index) {
            Some((name, flags)) => (name.clone(), Some(*flags)),
            None => (format!("if{index}").into(), None),
        })
    }
    pub fn link_name(&mut self, index: u32) -> Result<Vec<u8>> {
        Ok(self.known(index)?.0)
    }
    /// Read every link's name with one question, before a list that needs
    /// them.
    pub fn learn(&mut self) -> Result<()> {
        if self.links.is_empty() {
            self.links_matching(&Filter::default())?;
        }
        Ok(())
    }

    /// The links a filter admits, in the kernel's order.
    pub fn links_matching(&mut self, filter: &Filter) -> Result<Vec<Message>> {
        let list = if let Some(name) = &filter.dev {
            let found = self.find(name)?;
            vec![found.ok_or_else(|| say(&[b"Device \"", name, b"\" does not exist."], 1))?]
        } else if self.net.netlink() {
            let mut r = self.link_request(DUMP, 0);
            if let Some(m) = filter.master {
                r.u32(MASTER, m);
            }
            if let Some(k) = filter.kind.as_ref().filter(|k| !k.ends_with(b"_slave")) {
                r.nest(INFO, true, |r| {
                    r.name(KIND, k);
                });
            }
            self.ask(r)?
        } else {
            self.fallback_links(None)?
        };
        for m in &list {
            self.remember(m)?
        }
        let mut kept = vec![];
        for m in list {
            if filter.passes(&Link::parse(&m)?) {
                kept.push(m)
            }
        }
        Ok(kept)
    }

    fn link_show(&mut self, mut words: Words) -> Result<()> {
        let mut filter = Filter::default();
        while let Some(key) = words.next() {
            if key == b"help" {
                return Err(usage());
            }
            if key != b"novf" && !filter.take(self, key, &mut words)? {
                filter.device(key, &mut words)?
            }
        }
        for m in self.links_matching(&filter)? {
            let row = self.link_row(&Link::parse(&m)?)?;
            self.out.emit(self.w, row)?
        }
        self.out.close(self.w)
    }
    fn link_row(&mut self, l: &Link) -> Result<Row> {
        let mut row = self.out.row();
        self.link_heading(&mut row, l, true)?;
        if self.opt.brief {
            return Ok(row);
        }
        row.text("\n");
        self.link_hardware(&mut row, l, true)?;
        if let Some(alias) = l.attrs.text(ALIAS) {
            row.put("ifalias", alias);
            row.text("\n    alias ");
            row.text(alias)
        }
        self.link_stats(&mut row, l)?;
        self.link_alternatives(&mut row, l)?;
        Ok(row)
    }

    /// `NAME`, or `NAME@PARENT` for a link that has one.
    pub fn link_title(&mut self, l: &Link) -> Result<Vec<u8>> {
        let mut title = l.name().to_vec();
        if let Some(parent) = l.attrs.u32(PARENT) {
            title.push(b'@');
            title.extend(match parent {
                0 => b"NONE".into(),
                _ if l.attrs.get(PARENT_NAMESPACE).is_some() => format!("if{parent}").into(),
                _ => self.link_name(parent)?,
            })
        }
        Ok(title)
    }
    fn flag_names(&mut self, l: &Link) -> Result<Vec<String>> {
        let mut list = vec![];
        if l.flags & UP != 0 && l.flags & RUNNING == 0 {
            list.push("NO-CARRIER".into())
        }
        let mut rest = l.flags & !RUNNING;
        for (bit, name) in FLAGS {
            if rest & bit != 0 {
                list.push(name.into());
                rest &= !bit
            }
        }
        if rest != 0 {
            list.push(format!("{rest:x}"))
        }
        let parent = l.attrs.u32(PARENT).filter(|&p| p != 0);
        if let Some(p) = parent.filter(|_| l.attrs.get(PARENT_NAMESPACE).is_none()) {
            if self.known(p)?.1.is_some_and(|f| f & UP == 0) {
                list.push("M-DOWN".into())
            }
        }
        Ok(list)
    }

    /// The first line of a link, or its brief row. `alone` is off in the list
    /// of addresses, which leaves some fields out.
    pub fn link_heading(&mut self, row: &mut Row, l: &Link, alone: bool) -> Result<()> {
        let flags = self.flag_names(l)?;
        let title = self.link_title(l)?;
        let state = l.attrs.u8(STATE).map(|s| match STATES.get(s as usize) {
            Some(s) => s.to_string(),
            None => format!("{s:#x}"),
        });
        let state_paint = match state.as_deref() {
            Some("UP") => Some(Paint::Up),
            Some("DOWN") => Some(Paint::Down),
            _ => None,
        };
        let brief = self.opt.brief;
        if !brief {
            row.put("ifindex", l.index);
            row.text(format!("{}: ", l.index))
        }
        if let Some(parent) = l.attrs.u32(PARENT) {
            if l.attrs.get(PARENT_NAMESPACE).is_some() {
                row.put("link_index", parent)
            } else if parent == 0 {
                row.put("link", Json::Null)
            } else {
                let name = self.link_name(parent)?;
                row.put("link", name)
            }
        }
        row.put("ifname", l.name());
        if brief {
            row.paint(Some(Paint::Name), pad(&title, 17));
            if let Some(s) = &state {
                row.put("operstate", s.as_str());
                row.paint(state_paint, pad(s.as_bytes(), 15))
            }
            if alone {
                if let Some(a) = l.attrs.get(ADDRESS) {
                    let text = hardware_text(l.kind, a);
                    row.paint(Some(Paint::Mac), [&text[..], b" "].concat());
                    row.put("address", text)
                }
                row.text(format!("<{}> ", flags.join(",")));
                row.put("flags", Json::words(flags))
            }
            return Ok(());
        }
        row.paint(Some(Paint::Name), [&title[..], b": "].concat());
        row.text(format!("<{}> ", flags.join(",")));
        row.put("flags", Json::words(flags));
        if let Some(n) = l.attrs.u32(MTU) {
            row.number("mtu", "mtu", n)
        }
        if let Some(q) = l.attrs.text(QDISC) {
            row.word("qdisc", "qdisc", q)
        }
        if l.master() != 0 {
            let name = self.link_name(l.master())?;
            row.word("master", "master", &name)
        }
        if let Some(s) = state {
            row.put("operstate", s.as_str());
            row.text("state ");
            row.paint(state_paint, format!("{s} "))
        }
        if let Some(m) = l.attrs.u8(MODE).filter(|_| alone) {
            let name = match MODES.get(m as usize) {
                Some(m) => m.to_string(),
                None => format!("{m:#x}"),
            };
            row.word("linkmode", "mode", name.as_bytes())
        }
        if let Some(g) = l.attrs.u32(GROUP) {
            let name = self.name(Set::Group, g)?;
            row.word("group", "group", &name)
        }
        if let Some(n) = l.attrs.u32(QUEUE).filter(|&n| n != 0) {
            row.number("txqlen", "qlen", n)
        }
        trim(row);
        Ok(())
    }

    /// The link/KIND line, and with -details the lines after it.
    pub fn link_hardware(&mut self, row: &mut Row, l: &Link, alone: bool) -> Result<()> {
        let kind = match names::hardware(l.kind).filter(|_| !self.opt.numeric) {
            Some(name) => name.into(),
            None => format!("[{}]", l.kind),
        };
        row.put("link_type", kind.as_str());
        row.text(format!("    link/{kind}"));
        let address = l.attrs.get(ADDRESS);
        if let Some(a) = address {
            let text = hardware_text(l.kind, a);
            row.text(" ");
            row.paint(Some(Paint::Mac), &text);
            row.put("address", text)
        }
        if let Some(b) = l.attrs.get(BROADCAST) {
            let text = hardware_text(l.kind, b);
            if l.flags & POINTOPOINT != 0 {
                row.text(" peer ");
                row.put("link_pointtopoint", Json::True)
            } else {
                row.text(" brd ")
            }
            row.paint(Some(Paint::Mac), &text);
            row.put("broadcast", text)
        }
        if let Some(p) = l.attrs.get(PERMANENT).filter(|p| Some(*p) != address) {
            let text = hardware_text(l.kind, p);
            row.text(" permaddr ");
            row.paint(Some(Paint::Mac), &text);
            row.put("permaddr", text)
        }
        if let Some(n) = l.attrs.u32(PARENT_NAMESPACE) {
            row.put("link_netnsid", n);
            row.text(format!(" link-netnsid {n}"))
        }
        if !self.opt.details {
            return Ok(());
        }
        let mut gap = " ";
        for (attr, text, key) in [
            (30, "promiscuity", "promiscuity"),
            (61, "allmulti", "allmulti"),
            (50, "minmtu", "min_mtu"),
            (51, "maxmtu", "max_mtu"),
        ] {
            if let Some(n) = l.attrs.u32(attr) {
                row.text(std::mem::take(&mut gap));
                row.number(key, text, n)
            }
        }
        if let Some(info) = l.attrs.get(INFO) {
            self.link_kind(row, &Attrs::parse(info)?)?
        }
        let inet6 = l.attrs.nest(FAMILIES)?.nest(INET6.into())?;
        if let Some(mode) = inet6.u8(8).filter(|_| alone) {
            let name = match GENERATION.get(mode as usize) {
                Some(m) => m.to_string(),
                None => format!("{mode:#x}"),
            };
            row.word("inet6_addr_gen_mode", "addrgenmode", name.as_bytes())
        }
        for (attr, text, key) in SIZES {
            if let Some(n) = l.attrs.u32(attr) {
                row.number(key, text, n)
            }
        }
        for (attr, text) in [(57, "parentbus"), (56, "parentdev")] {
            if let Some(name) = l.attrs.text(attr) {
                row.word(text, text, name)
            }
        }
        Ok(())
    }
    /// A virtual link's kind, with the settings of a VLAN.
    fn link_kind(&mut self, row: &mut Row, info: &Attrs) -> Result<()> {
        let mut json = vec![];
        if let Some(kind) = info.text(KIND) {
            json.push(("info_kind", kind.into()));
            row.text("\n    ");
            row.text(kind);
            row.text(" ");
            if let Some(data) = info.get(DATA).filter(|_| kind == b"vlan") {
                json.push(("info_data", vlan(row, &Attrs::parse(data)?)))
            }
        }
        if let Some(kind) = info.text(PORT_KIND) {
            json.push(("info_slave_kind", kind.into()));
            row.text("\n    ");
            row.text(kind);
            row.text("_slave ")
        }
        row.put("linkinfo", Json::Object(json));
        Ok(())
    }
    /// The alternative names of a link.
    pub fn link_alternatives(&mut self, row: &mut Row, l: &Link) -> Result<()> {
        let mut others = vec![];
        for (kind, value) in l.attrs.nest(PROPERTIES)?.0 {
            if kind == OTHER_NAME {
                let name = value.split(|&b| b == 0).next().unwrap_or_default();
                row.text("\n    altname ");
                row.text(name);
                others.push(name)
            }
        }
        if !others.is_empty() {
            row.put("altnames", Json::words(others))
        }
        Ok(())
    }

    /// The counters of struct rtnl_link_stats64, with -statistics.
    pub fn link_stats(&mut self, row: &mut Row, l: &Link) -> Result<()> {
        let Some(data) = l.attrs.get(STATS).filter(|_| self.opt.stats > 0) else {
            return Ok(());
        };
        let n = |i: usize| -> u64 {
            let bytes = data.get(8 * i..8 * i + 8).and_then(|b| b.try_into().ok());
            bytes.map_or(0, u64::from_ne_bytes)
        };
        let changes = l.attrs.u32(35).unwrap_or(0).into();
        let all = self.opt.stats > 1;
        // Each column: its heading, the least width, and its counter.
        type Column = (&'static str, usize, u64);
        let rx: [Column; 6] = [
            ("bytes", 10, n(2)),
            ("packets", 7, n(0)),
            ("errors", 6, n(4)),
            ("dropped", 7, n(6)),
            ("missed", 7, n(15)),
            ("mcast", 7, n(8)),
        ];
        let tx: [Column; 6] = [
            ("bytes", 10, n(3)),
            ("packets", 7, n(1)),
            ("errors", 6, n(5)),
            ("dropped", 7, n(7)),
            ("carrier", 7, n(17)),
            ("collsns", 7, n(9)),
        ];
        let rx_errors: [Column; 5] = [
            ("length", 7, n(10)),
            ("crc", 6, n(12)),
            ("frame", 7, n(13)),
            ("fifo", 7, n(14)),
            ("overrun", 7, n(11)),
        ];
        let tx_errors: [Column; 5] = [
            ("aborted", 7, n(16)),
            ("fifo", 6, n(18)),
            ("window", 7, n(20)),
            ("heartbt", 7, n(19)),
            ("transns", 7, changes),
        ];
        let (human, iec) = (self.opt.human, self.opt.iec);
        let width = |i: usize| {
            [rx[i], tx[i]]
                .iter()
                .map(|c| scaled(c.2, human, iec).len().max(c.1))
                .max()
                .unwrap_or(0)
        };
        let mut table = |title: &str, columns: &[Column], wide: bool, tail: &str| {
            let mut heads = format!("\n    {title}");
            // The first counter of a wide table also fills its title's place.
            let indent = if wide { 4 } else { 4 + title.len() };
            let mut values = format!("\n{:indent$}", "");
            for (i, (head, least, value)) in columns.iter().enumerate() {
                let value = scaled(*value, human, iec);
                let w = if wide {
                    width(i)
                } else {
                    value.len().max(*least)
                };
                let first = wide && i == 0;
                let gap = if first { "" } else { " " };
                let h = if first { w - title.len() } else { w };
                heads.push_str(&format!("{gap}{head:>h$}"));
                values.push_str(&format!("{gap}{value:>w$}"));
            }
            row.text(heads + tail);
            row.text(values + " ")
        };
        let tail = "           ";
        table("RX:", &rx, true, tail);
        if all {
            table("RX errors:", &rx_errors, false, "")
        }
        table("TX:", &tx, true, tail);
        if all {
            table("TX errors:", &tx_errors, false, "")
        }
        let object = |list: &[(&'static str, u64)]| {
            Json::Object(list.iter().map(|&(k, v)| (k, v.into())).collect())
        };
        let mut received = vec![
            ("bytes", n(2)),
            ("packets", n(0)),
            ("errors", n(4)),
            ("dropped", n(6)),
            ("over_errors", n(11)),
            ("multicast", n(8)),
        ];
        let mut sent = vec![
            ("bytes", n(3)),
            ("packets", n(1)),
            ("errors", n(5)),
            ("dropped", n(7)),
            ("carrier_errors", n(17)),
            ("collisions", n(9)),
        ];
        if all {
            received.extend([
                ("length_errors", n(10)),
                ("crc_errors", n(12)),
                ("frame_errors", n(13)),
                ("fifo_errors", n(14)),
                ("missed_errors", n(15)),
            ]);
            sent.extend([
                ("aborted_errors", n(16)),
                ("fifo_errors", n(18)),
                ("window_errors", n(20)),
                ("heartbeat_errors", n(19)),
                ("carrier_changes", changes),
            ])
        }
        row.put(
            "stats64",
            Json::Object(vec![("rx", object(&received)), ("tx", object(&sent))]),
        );
        Ok(())
    }

    fn link_delete(&mut self, mut words: Words) -> Result<()> {
        let (mut dev, mut group, mut kind) = (None, None, None);
        while let Some(key) = words.next() {
            match key {
                b"group" => {
                    group = Some(self.numbered(
                        Set::Group,
                        words.value()?,
                        "Invalid \"group\" value\n",
                    )?)
                }
                b"type" => {
                    kind = Some(words.value()?);
                    // The rest are that kind's own arguments.
                    if let Some(word) = words.next() {
                        return Err(garbage("type", word));
                    }
                }
                _ => {
                    let name = if key == b"dev" { words.value()? } else { key };
                    if dev.is_some() {
                        return Err(garbage("dev", name));
                    }
                    dev = Some(interface(name, "\"dev\"", usize::MAX)?)
                }
            }
        }
        if dev.is_none() && group.is_none() {
            return Err(needs_device());
        }
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let index = dev.map(|d| self.index(d)).transpose()?.unwrap_or(0);
        let mut r = Request::new(DELETE, 0, &header(0, index, 0, 0));
        if let Some(g) = group.filter(|_| dev.is_none()) {
            r.u32(GROUP, g);
        }
        if let Some(k) = kind {
            r.nest(INFO, false, |r| {
                r.name(KIND, k);
            });
        }
        self.ask(r).map(drop)
    }

    fn link_property(&mut self, mut words: Words) -> Result<()> {
        let (kind, flags) = match words.next() {
            Some(b"add") => (NEW_PROPERTY, CREATE | EXCLUSIVE | 0x800),
            Some(b"del") => (DELETE_PROPERTY, 0),
            Some(_) => return Err(say(&[b"Operator required"], 255)),
            None => return Err(usage()),
        };
        let (mut dev, mut names) = (None, vec![]);
        while let Some(key) = words.next() {
            match key {
                b"altname" => names.push(words.value()?),
                b"dev" => once(&mut dev, "dev", key, words.value()?)?,
                name if dev.is_none() => dev = Some(name),
                _ => return Err(garbage("dev", key)),
            }
        }
        let dev = dev.ok_or_else(needs_device)?;
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let index = self.index(dev)?;
        let mut r = Request::new(kind, flags, &header(0, index, 0, 0));
        r.nest(PROPERTIES, true, |r| {
            for name in names {
                r.name(OTHER_NAME, name);
            }
        });
        self.ask(r).map(drop)
    }

    fn link_set(&mut self, mut words: Words) -> Result<()> {
        let mut c = Changes::default();
        c.read(self, &mut words, false)?;
        if c.dev.is_none() && c.group.is_none() {
            return Err(needs_device());
        }
        if !self.net.netlink() {
            return self.fallback_set(&c);
        }
        let found = match c.dev {
            Some(d) => Some(self.find(d)?.ok_or_else(|| no_device(d))?),
            None => None,
        };
        let mut index = 0;
        if let Some(m) = &found {
            let l = Link::parse(m)?;
            index = l.index;
            let wanted = l.attrs.get(ADDRESS).map_or(0, <[u8]>::len);
            for a in [&c.address, &c.broadcast].into_iter().flatten() {
                if a.len() != wanted {
                    let text = format!(
                        "Invalid address length {} - must be {wanted} bytes",
                        a.len()
                    );
                    return Err(say(&[text.as_bytes()], 1));
                }
            }
        }
        let r = c.request(self, 0, index)?;
        self.ask(r).map(drop)
    }

    fn link_add(&mut self, flags: u16, mut words: Words) -> Result<()> {
        let mut c = Changes::default();
        c.read(self, &mut words, true)?;
        if c.kind.is_none() {
            return Err(say(
                &[b"Not enough information: \"type\" argument is required"],
                1,
            ));
        }
        if !self.net.netlink() {
            return Err(unsupported());
        }
        let index = c.index.unwrap_or(0);
        let r = c.request(self, flags, index)?;
        self.ask(r).map(drop)
    }
}

fn needs_device() -> std::io::Error {
    say(
        &[b"Not enough information: \"dev\" argument is required."],
        255,
    )
}
pub fn pad(text: &[u8], width: usize) -> Vec<u8> {
    let mut v = text.to_vec();
    v.resize(width.max(text.len() + 1), b' ');
    v
}
/// Drop the blank after the last field of a line.
fn trim(row: &mut Row) {
    if row.text.last() == Some(&b' ') {
        row.text.pop();
    }
}
/// A link-layer address: dotted for an IPv4 tunnel, IPv6 for an IPv6 one,
/// and hexadecimal octets otherwise.
pub fn hardware_text(kind: u16, bytes: &[u8]) -> Vec<u8> {
    let tunnel = matches!(kind, 768 | 776 | 778) && bytes.len() == 4
        || matches!(kind, 769 | 823) && bytes.len() == 16;
    match address(bytes).filter(|_| tunnel) {
        Some(ip) => bu_inet::presentation(ip).to_string().into(),
        None => hexadecimal(bytes),
    }
}
/// A counter, with -human-readable in the largest unit it fills.
fn scaled(n: u64, human: bool, iec: bool) -> String {
    let base = if iec { 1024.0 } else { 1000.0 };
    if !human || (n as f64) < base {
        return n.to_string();
    }
    let mut value = n as f64;
    let mut unit = ' ';
    for u in "kMGTPE".chars() {
        if value < base {
            break;
        }
        value /= base;
        unit = u
    }
    let digits = match value {
        v if v < 10.0 => 2,
        v if v < 100.0 => 1,
        _ => 0,
    };
    format!("{value:.digits$}{unit}{}", if iec { "i" } else { "" })
}

fn vlan(row: &mut Row, data: &Attrs) -> Json {
    let mut json = vec![];
    if let Some(p) = data.get(5).and_then(|p| <[u8; 2]>::try_from(p).ok()) {
        let name = match u16::from_be_bytes(p) {
            0x8100 => "802.1Q".into(),
            0x88a8 => "802.1ad".into(),
            other => format!("[{other}]"),
        };
        row.text(format!("protocol {name} "));
        json.push(("protocol", name.into()))
    }
    if let Some(id) = data.u16(1) {
        row.text(format!("id {id} "));
        json.push(("id", u32::from(id).into()))
    }
    if let Some(flags) = data.u32(2) {
        let list: Vec<_> = VLAN_FLAGS
            .iter()
            .filter(|f| flags & f.0 != 0)
            .map(|f| f.1)
            .collect();
        row.text(format!("<{}> ", list.join(",")));
        json.push(("flags", Json::words(list)))
    }
    Json::Object(json)
}

/// What `ip link set` and `ip link add` ask for.
#[derive(Default)]
pub struct Changes<'a> {
    pub dev: Option<&'a [u8]>,
    pub flags: u32,
    pub mask: u32,
    pub mtu: Option<u32>,
    group: Option<u32>,
    index: Option<u32>,
    address: Option<Vec<u8>>,
    broadcast: Option<Vec<u8>>,
    kind: Option<&'a [u8]>,
    /// The kind's own settings, as attributes.
    data: Vec<(u16, Vec<u8>)>,
    /// The peer of a new veth link.
    peer: Option<Box<Changes<'a>>>,
    link: Option<&'a [u8]>,
    /// The other attributes, in the order given.
    attrs: Vec<(u16, Vec<u8>)>,
    generation: Option<u8>,
    namespace: Option<std::fs::File>,
}
impl<'a> Changes<'a> {
    fn flag(&mut self, bit: u32, on: bool) {
        self.mask |= bit;
        self.flags = if on {
            self.flags | bit
        } else {
            self.flags & !bit
        }
    }
    fn number(&mut self, attr: u16, name: &str, words: &mut Words<'a>) -> Result<()> {
        let n = words.number(&format!("Invalid \"{name}\" value\n"))?;
        self.attrs.push((attr, n.to_ne_bytes().into()));
        Ok(())
    }
    fn read(&mut self, ip: &mut Ip, words: &mut Words<'a>, new: bool) -> Result<()> {
        let (mut name, mut named) = (None, false);
        while let Some(key) = words.next() {
            match key {
                b"up" => self.flag(UP, true),
                b"down" => self.flag(UP, false),
                b"arp" => self.flag(0x80, !words.on_off("arp")?),
                b"dynamic" => self.flag(0x8000, words.on_off("dynamic")?),
                b"multicast" => self.flag(0x1000, words.on_off("multicast")?),
                b"allmulticast" => self.flag(0x200, words.on_off("allmulticast")?),
                b"promisc" => self.flag(0x100, words.on_off("promisc")?),
                b"trailers" => self.flag(0x20, !words.on_off("trailers")?),
                b"txqueuelen" | b"qlen" | b"txqlen" => self.number(QUEUE, "txqueuelen", words)?,
                b"mtu" => {
                    let n = words.number("Invalid \"mtu\" value\n")?;
                    self.mtu = Some(n);
                    self.attrs.push((MTU, n.to_ne_bytes().into()))
                }
                b"numtxqueues" => self.number(TX_QUEUES, "numtxqueues", words)?,
                b"numrxqueues" => self.number(RX_QUEUES, "numrxqueues", words)?,
                b"gso_max_size" => self.number(41, "gso_max_size", words)?,
                b"gso_max_segs" => self.number(40, "gso_max_segs", words)?,
                b"gro_max_size" => self.number(58, "gro_max_size", words)?,
                b"gso_ipv4_max_size" => self.number(63, "gso_ipv4_max_size", words)?,
                b"gro_ipv4_max_size" => self.number(64, "gro_ipv4_max_size", words)?,
                b"index" if new => {
                    let word = words.value()?;
                    let n = number(word).filter(|&n| n > 0 && n <= i32::MAX as u32);
                    self.index = Some(n.ok_or_else(|| wrong(word, "Invalid \"index\" value"))?)
                }
                b"address" => self.address = Some(hardware(words.value()?)?),
                b"broadcast" | b"brd" => self.broadcast = Some(hardware(words.value()?)?),
                b"alias" => self.attrs.push((ALIAS, words.value()?.into())),
                b"name" => {
                    let word = interface(words.value()?, "\"name\"", LONGEST)?;
                    once(&mut name, "name", word, word)?;
                    if !new {
                        self.attrs.push((NAME, [word, b"\0"].concat()))
                    }
                }
                b"group" => {
                    let word = words.value()?;
                    self.group = Some(ip.numbered(Set::Group, word, "Invalid \"group\" value\n")?)
                }
                b"master" => {
                    let index = ip.master(words)?;
                    self.attrs.push((MASTER, index.to_ne_bytes().into()))
                }
                b"nomaster" => self.attrs.push((MASTER, vec![0; 4])),
                b"addrgenmode" => {
                    let word = words.value()?;
                    let mode = GENERATION.iter().position(|m| m.as_bytes() == word);
                    let mode =
                        mode.ok_or_else(|| wrong(word, "Invalid address generation mode\n"))?;
                    self.generation = Some(mode as u8)
                }
                b"mode" => {
                    let word = words.value()?;
                    let mode = match word {
                        b"default" => 0,
                        b"dormant" => 1,
                        _ => return Err(wrong(word, "Invalid link mode\n")),
                    };
                    self.attrs.push((MODE, vec![mode]))
                }
                b"state" => {
                    let word = words.value()?;
                    let state = STATES
                        .iter()
                        .position(|s| s.as_bytes().eq_ignore_ascii_case(word));
                    let state = state.ok_or_else(|| wrong(word, "Invalid operstate\n"))?;
                    self.attrs.push((STATE, vec![state as u8]))
                }
                b"carrier" => {
                    let on = words.on_off("carrier")?;
                    self.attrs.push((CARRIER, vec![on.into()]))
                }
                b"protodown" => {
                    let on = words.on_off("protodown")?;
                    self.attrs.push((PROTODOWN, vec![on.into()]))
                }
                b"netns" => {
                    let word = words.value()?;
                    if let Some(pid) = number(word) {
                        self.attrs.push((NAMESPACE_PID, pid.to_ne_bytes().into()))
                    } else {
                        use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
                        let path = std::path::Path::new("/run/netns")
                            .join(std::ffi::OsStr::from_bytes(word));
                        let file = std::fs::File::open(path)
                            .map_err(|_| wrong(word, "Invalid \"netns\" value\n"))?;
                        self.attrs
                            .push((NAMESPACE_FD, file.as_raw_fd().to_ne_bytes().into()));
                        self.namespace = Some(file)
                    }
                }
                b"link" if new => self.link = Some(words.value()?),
                b"type" => {
                    self.kind = Some(words.value()?);
                    self.kind_settings(ip, words)?;
                    break;
                }
                // Settings of virtual functions and programs that Breenix's
                // drivers do not have.
                b"vf" | b"xdp" | b"xdpgeneric" | b"xdpdrv" | b"xdpoffload" => {
                    return Err(say(&[b"ip: link set \"", key, b"\" is not supported"], 1))
                }
                _ => {
                    let name = if key == b"dev" { words.value()? } else { key };
                    if self.dev.is_some() {
                        return Err(garbage("dev", name));
                    }
                    self.dev = Some(interface(name, "\"dev\"", usize::MAX)?);
                    named = true
                }
            }
        }
        if new {
            if named && name.is_some() {
                let text = b"both \"name\" and \"dev\" cannot be used when creating devices.";
                return Err(say(&[text], 255));
            }
            // The kernel refuses a name that is too long. Leaving it out would
            // make a link with a name of the kernel's choice.
            self.dev = name.or(self.dev);
            if let Some(name) = self.dev {
                self.attrs.push((NAME, [name, b"\0"].concat()))
            }
        }
        Ok(())
    }
    /// The arguments after `type KIND`.
    fn kind_settings(&mut self, ip: &mut Ip, words: &mut Words<'a>) -> Result<()> {
        let kind = self.kind.unwrap_or_default();
        let (mut flags, mut mask) = (0u32, 0u32);
        while let Some(key) = words.next() {
            match (kind, key) {
                (b"vlan", b"id") => {
                    let word = words.value()?;
                    let id = number(word).and_then(|n| u16::try_from(n).ok());
                    let id = id.ok_or_else(|| wrong(word, "id is invalid"))?;
                    self.data.push((1, id.to_ne_bytes().into()))
                }
                (b"vlan", b"protocol") => {
                    let word = words.value()?;
                    let protocol: u16 = match word.to_ascii_lowercase().as_slice() {
                        b"802.1q" => 0x8100,
                        b"802.1ad" => 0x88a8,
                        _ => return Err(wrong(word, "protocol is invalid\n")),
                    };
                    self.data.push((5, protocol.to_be_bytes().into()))
                }
                (b"vlan", _) if VLAN_FLAGS.iter().any(|f| f.2.as_bytes() == key) => {
                    let (bit, _, name) = VLAN_FLAGS[VLAN_FLAGS
                        .iter()
                        .position(|f| f.2.as_bytes() == key)
                        .unwrap_or(0)];
                    mask |= bit;
                    if words.on_off(name)? {
                        flags |= bit
                    }
                }
                (b"veth", b"peer") => {
                    let mut peer = Changes::default();
                    peer.read(ip, words, true)?;
                    self.peer = Some(peer.into())
                }
                _ => {
                    let text = [kind, b": unknown option \"", key, b"\"?"].concat();
                    return Err(say(&[&text], 255));
                }
            }
        }
        if mask != 0 {
            let both = [flags.to_ne_bytes(), mask.to_ne_bytes()].concat();
            self.data.push((2, both))
        }
        Ok(())
    }
    /// Whether only the settings that an ioctl can make are asked for.
    pub fn simple(&self) -> bool {
        self.group.is_none()
            && self.address.is_none()
            && self.broadcast.is_none()
            && self.kind.is_none()
            && self.generation.is_none()
            && self.mask & !UP == 0
            && self.attrs.iter().all(|a| a.0 == MTU)
    }
    fn request(&self, ip: &mut Ip, flags: u16, index: u32) -> Result<Request> {
        let mut r = Request::new(NEW, flags, &header(0, index, self.flags, self.mask));
        self.attributes(ip, &mut r)?;
        Ok(r)
    }
    fn attributes(&self, ip: &mut Ip, r: &mut Request) -> Result<()> {
        for (attr, value) in &self.attrs {
            r.attr(*attr, value);
        }
        if let Some(a) = &self.address {
            r.attr(ADDRESS, a);
        }
        if let Some(b) = &self.broadcast {
            r.attr(BROADCAST, b);
        }
        if let Some(g) = self.group {
            r.u32(GROUP, g);
        }
        if let Some(name) = self.link {
            let parent = ip.index(name)?;
            r.u32(PARENT, parent);
        }
        if let Some(mode) = self.generation {
            r.nest(FAMILIES, true, |r| {
                r.nest(INET6.into(), true, |r| {
                    r.attr(8, &[mode]);
                });
            });
        }
        let Some(kind) = self.kind else {
            return Ok(());
        };
        let mut inner = Ok(());
        r.nest(INFO, true, |r| {
            r.name(KIND, kind);
            if self.data.is_empty() && self.peer.is_none() {
                return;
            }
            r.nest(DATA, true, |r| {
                for (attr, value) in &self.data {
                    r.attr(*attr, value);
                }
                if let Some(p) = &self.peer {
                    // The peer is a whole link message inside an attribute.
                    r.nest(1, true, |r| {
                        r.raw(&header(0, p.index.unwrap_or(0), p.flags, p.mask));
                        inner = p.attributes(ip, r);
                    });
                }
            });
        });
        inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_take_units() {
        assert_eq!(scaled(1_442_280, true, false), "1.44M");
        assert_eq!(scaled(1_442_280, true, true), "1.38Mi");
        assert_eq!(scaled(999, true, false), "999");
        assert_eq!(scaled(1_442_280, false, true), "1442280");
    }
}
