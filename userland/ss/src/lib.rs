//! Sockets, as ss(8) lists them: from sock_diag(7), or from the
//! proc_pid_net(5) tables of a kernel without it, as Breenix is.
#![forbid(unsafe_code)]
mod detail;
mod filter;
mod sock;
mod table;

use bu_netcfg::{entry, fields, lines, optional, refuse, Args, Net, Result};
use bu_opt::{getopt_native, Arg, Spec};
use filter::{Filter, Parser, ALL, CLOSED, ESTABLISHED, LISTENING, OPEN, STATES};
use sock::{End, Kind, Socket, Wanted, INET, PACKET, UNIX};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use table::{Column, Row, Table, COLUMNS};

const HELP: &str = "Usage: ss [OPTION]... [state STATE]... [exclude STATE]... [EXPRESSION]
Show sockets: the connected ones unless an option or a filter says otherwise.

  -a, --all             show sockets in every state
  -l, --listening       show listening and unconnected sockets
  -t, -u, -w            show TCP, UDP, or raw sockets (--tcp, --udp, --raw)
  -x, -0                show Unix or packet sockets (--unix, --packet)
  -4, -6                show one IP version (--ipv4, --ipv6)
  -f, --family=FAMILY   show inet, inet6, unix, link, or netlink sockets
  -A, --query=KIND,...  show these kinds, less those after a `!': all,
                        inet, tcp, udp, raw, unix, unix_stream,
                        unix_dgram, unix_seqpacket, packet, packet_raw,
                        packet_dgram, and netlink (also --socket)
  -F, --filter=FILE     read an expression from FILE
  -n, --numeric         show numbers in place of service names
  -r, --resolve         show host names in place of addresses
  -o, --options         show timers
  -e, --extended        show the user, inode, and cookie of each socket
  -m, --memory          show the memory each socket uses
  -i, --info            show the state of TCP connections
  -p, --processes       show the processes that hold each socket
      --tos             show the type of service
      --cgroup          show the control group
      --inet-sockopt    show the options set on each socket
  -s, --summary         count the sockets
  -H, --no-header       leave the headings out
  -Q, --no-queues       leave the queues out
  -O, --oneline         keep the details of a socket on its line
  -h, --help            show this help
  -V, --version         show the version

STATE is a TCP state such as established or listening, or one of all,
connected, synchronized, bucket, and big. EXPRESSION joins tests with and, or,
not, and parentheses: src HOST:PORT, dst HOST:PORT, sport = :PORT, dport = :PORT,
dev DEVICE, and fwmark MARK. ss(8) describes them.";

pub fn main(args: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    entry("ss", env!("CARGO_PKG_VERSION"), HELP, args, run)
}

const OPTIONS: [Spec; 28] = [
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
    Spec::new("numeric", Some('n'), Arg::Flag),
    Spec::new("resolve", Some('r'), Arg::Flag),
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("listening", Some('l'), Arg::Flag),
    Spec::new("options", Some('o'), Arg::Flag),
    Spec::new("extended", Some('e'), Arg::Flag),
    Spec::new("memory", Some('m'), Arg::Flag),
    Spec::new("processes", Some('p'), Arg::Flag),
    Spec::new("info", Some('i'), Arg::Flag),
    Spec::new("summary", Some('s'), Arg::Flag),
    Spec::new("tos", None, Arg::Flag),
    Spec::new("cgroup", None, Arg::Flag),
    Spec::new("inet-sockopt", None, Arg::Flag),
    Spec::new("ipv4", Some('4'), Arg::Flag),
    Spec::new("ipv6", Some('6'), Arg::Flag),
    Spec::new("packet", Some('0'), Arg::Flag),
    Spec::new("tcp", Some('t'), Arg::Flag),
    Spec::new("udp", Some('u'), Arg::Flag),
    Spec::new("raw", Some('w'), Arg::Flag),
    Spec::new("unix", Some('x'), Arg::Flag),
    Spec::new("family", Some('f'), Arg::Required),
    Spec::new("query", Some('A'), Arg::Required),
    Spec::new("socket", None, Arg::Required),
    Spec::new("filter", Some('F'), Arg::Required),
    Spec::new("no-header", Some('H'), Arg::Flag),
    Spec::new("oneline", Some('O'), Arg::Flag),
];
const NO_QUEUES: Spec = Spec::new("no-queues", Some('Q'), Arg::Flag);

/// The kinds that a word of -A names.
fn query(word: &[u8]) -> Option<u16> {
    Some(match word {
        b"all" => Kind::Netlink as u16 | PACKET | UNIX | INET,
        b"inet" => INET,
        b"tcp" => Kind::Tcp as u16,
        b"udp" => Kind::Udp as u16,
        b"raw" => Kind::Raw as u16,
        b"unix" => UNIX,
        b"unix_stream" => Kind::UnixStream as u16,
        b"unix_dgram" => Kind::UnixDatagram as u16,
        b"unix_seqpacket" => Kind::UnixPacket as u16,
        b"packet" => PACKET,
        b"packet_raw" => Kind::PacketRaw as u16,
        b"packet_dgram" => Kind::PacketDatagram as u16,
        b"netlink" => Kind::Netlink as u16,
        _ => return None,
    })
}

/// The options that choose sockets, as they add up.
#[derive(Default)]
struct Choice {
    kinds: u16,
    states: u16,
    version: Option<u8>,
    inet: bool,
}
impl Choice {
    fn add(&mut self, kinds: u16, states: u16) {
        self.kinds |= kinds;
        self.states |= states
    }
    fn family(&mut self, word: &[u8]) -> Result<()> {
        match word {
            b"inet" | b"inet6" => {
                self.version = Some(if word == b"inet" { 4 } else { 6 });
                self.states |= OPEN;
                self.inet = true
            }
            b"unix" => self.add(UNIX, OPEN),
            b"link" => self.add(PACKET, CLOSED),
            b"netlink" => self.add(Kind::Netlink as u16, CLOSED),
            _ => return Err(misuse(&[b"\"", word, b"\" is invalid family"])),
        }
        Ok(())
    }
    fn query(&mut self, list: &[u8]) -> Result<()> {
        self.states |= OPEN;
        for word in list.split(|&b| b == b',') {
            let (name, off) = match word.strip_prefix(b"!") {
                Some(w) => (w, true),
                None => (word, false),
            };
            let bits = match query(name) {
                Some(bits) => bits,
                // Kinds that no table here holds are never listed.
                None if off && UNSUPPORTED.contains(&name) => 0,
                None => return Err(misuse(&[b"\"", name, b"\" is illegal socket table id"])),
            };
            if off {
                self.kinds &= !bits
            } else {
                self.kinds |= bits
            }
        }
        Ok(())
    }
}
const UNSUPPORTED: [&[u8]; 7] = [
    b"dccp",
    b"sctp",
    b"mptcp",
    b"vsock_stream",
    b"vsock_dgram",
    b"tipc",
    b"xdp",
];

fn misuse(text: &[&[u8]]) -> std::io::Error {
    refuse(
        [b"ss: ", &text.concat()[..], b"\n", HELP.as_bytes(), b"\n"].concat(),
        255,
    )
}

fn run(net: &mut Net, argv: Args, w: &mut dyn Write) -> Result<()> {
    let args: Vec<OsString> = argv
        .iter()
        .map(|a| OsString::from_vec(a.to_vec()))
        .collect();
    let table: Vec<Spec> = OPTIONS.into_iter().chain([NO_QUEUES]).collect();
    let parsed = getopt_native(&table, &args).map_err(|e| misuse(&[e.as_bytes()]))?;
    let mut chosen = Choice::default();
    let mut text = vec![];
    for o in &parsed.options {
        let value = o.value.map(OsStr::as_bytes).unwrap_or_default();
        match o.name {
            "help" => return Ok(writeln!(w, "{HELP}")?),
            "version" => {
                return Ok(writeln!(
                    w,
                    "{}",
                    bu_diag::version_line("ss", env!("CARGO_PKG_VERSION"))
                )?)
            }
            "tcp" => chosen.add(Kind::Tcp as u16, OPEN),
            "udp" => chosen.add(Kind::Udp as u16, ESTABLISHED),
            "raw" => chosen.add(Kind::Raw as u16, ESTABLISHED),
            "unix" => chosen.family(b"unix")?,
            "packet" => chosen.family(b"link")?,
            "ipv4" => chosen.family(b"inet")?,
            "ipv6" => chosen.family(b"inet6")?,
            "family" if value == b"help" => return Ok(writeln!(w, "{HELP}")?),
            "family" => chosen.family(value)?,
            "query" | "socket" => chosen.query(value)?,
            "filter" => {
                text = std::fs::read(OsStr::from_bytes(value)).map_err(|e| {
                    let why = bu_netcfg::kernel::strerror(e.raw_os_error().unwrap_or(0));
                    refuse(format!("fopen filter file: {why}\n"), 255)
                })?
            }
            _ => (),
        }
    }
    let has = |name: &str| parsed.options.iter().any(|o| o.name == name);
    if has("summary") {
        summary(net, w)?;
        if chosen.kinds == 0 && !chosen.inet && parsed.operands.is_empty() {
            return Ok(());
        }
    }
    // The states named before the expression replace every other choice.
    let mut words = parsed.operands.iter().map(|o| o.as_bytes()).peekable();
    let mut states = None;
    while let Some(key) = words.next_if(|w| matches!(*w, b"state" | b"exclude")) {
        let incomplete = || refuse("Command line is not complete. Try option \"help\"\n", 255);
        let bits = filter::states(words.next().ok_or_else(incomplete)?)?;
        states = Some(if key == b"state" {
            states.unwrap_or(0) | bits
        } else {
            states.unwrap_or(ALL) & !bits
        })
    }
    let states = states.unwrap_or(if has("all") {
        ALL
    } else if has("listening") {
        LISTENING | CLOSED
    } else if chosen.states != 0 {
        chosen.states
    } else {
        OPEN
    });
    if chosen.inet && chosen.kinds & INET == 0 {
        chosen.kinds |= INET
    } else if chosen.kinds == 0 && (has("query") || has("socket")) {
        return Err(refuse(
            "ss: no socket tables to show with such filter.\n",
            0,
        ));
    } else if chosen.kinds == 0 {
        chosen.kinds = query(b"all").unwrap_or(0)
    }
    let kinds = chosen.kinds;
    let expression = words.collect::<Vec<_>>().join(&b' ');
    let needs = Parser::needs_interfaces(&expression) || Parser::needs_interfaces(&text);
    let mut interfaces = if needs {
        sock::interfaces(net)?
    } else {
        vec![]
    };
    let first = Parser::new(net, kinds, chosen.version, &interfaces, &text).parse()?;
    let filter = Filter::And(
        first.into(),
        Parser::new(net, kinds, chosen.version, &interfaces, &expression)
            .parse()?
            .into(),
    );

    // The bits of inet_diag_req_v2's extensions are their numbers less one.
    let extensions = [
        ("memory", 7),
        ("info", 2),
        ("info", 4),
        ("tos", 5),
        ("tos", 6),
    ];
    let more = extensions
        .iter()
        .filter(|x| has(x.0))
        .fold(0, |m, x| m | 1u8 << (x.1 - 1));
    let wanted = Wanted {
        kinds,
        states,
        version: chosen.version,
        more,
    };
    let mut list = sock::sockets(net, &wanted)?;
    list.retain(|s| filter.admits(s));
    let bound = |s: &Socket| s.interface != 0 || matches!(s.local, End::Packet(_, n) if n != 0);
    if !needs && list.iter().any(bound) {
        interfaces = sock::interfaces(net)?
    }

    let mut shown = [true; COLUMNS];
    shown[Column::Kind as usize] = kinds.count_ones() > 1;
    shown[Column::State as usize] = states.count_ones() > 1;
    shown[Column::Received as usize] = !has("no-queues");
    shown[Column::Sent as usize] = !has("no-queues");
    shown[Column::Process as usize] = has("processes");
    let mut show = Show {
        owners: if has("processes") {
            owners(net)
        } else {
            HashMap::new()
        },
        services: services(net),
        protocols: optional(net.root.join("etc/protocols")).unwrap_or_default(),
        groups: HashMap::new(),
        interfaces,
        net,
        numeric: has("numeric"),
        resolve: has("resolve"),
        timer: has("options") || has("extended"),
        extended: has("extended"),
        memory: has("memory"),
        info: has("info"),
        tos: has("tos"),
        cgroup: has("cgroup"),
        options: has("inet-sockopt"),
        oneline: has("oneline"),
    };
    let rows = list.iter().map(|s| show.row(s)).collect();
    let table = Table {
        shown,
        heading: !has("no-header"),
        rows,
    };
    table.print(w)
}

/// The services(5) file.
pub(crate) struct Services(Vec<u8>);
pub(crate) fn services(net: &Net) -> Services {
    Services(optional(net.root.join("etc/services")).unwrap_or_default())
}
impl Services {
    fn rows<'a>(&'a self, protocol: &'a str) -> impl Iterator<Item = (u16, Vec<&'a [u8]>)> {
        lines(&self.0).filter_map(move |line| {
            let mut f = bu_inet::fields(line);
            let name = f.next()?;
            let port = f
                .next()?
                .strip_suffix(protocol.as_bytes())?
                .strip_suffix(b"/")?;
            Some((
                bu_netcfg::num(port).ok()?,
                std::iter::once(name).chain(f).collect(),
            ))
        })
    }
    pub(crate) fn port(&self, name: &[u8], protocol: &str) -> Option<u32> {
        let mut rows = self.rows(protocol);
        rows.find(|(_, names)| names.contains(&name))
            .map(|(port, _)| port.into())
    }
    fn name(&self, port: u16, protocol: &str) -> Option<Vec<u8>> {
        self.rows(protocol)
            .find(|(p, _)| *p == port)
            .map(|(_, names)| names[0].into())
    }
}

/// Every process that has a socket open, by the socket's inode.
fn owners(net: &Net) -> HashMap<u32, Vec<u8>> {
    let proc = bu_proc::Proc::new(&net.root);
    let mut map: HashMap<u32, Vec<u8>> = HashMap::new();
    let mut ids: Vec<u32> = proc
        .entries("")
        .unwrap_or_default()
        .iter()
        .filter_map(|n| n.to_str()?.parse().ok())
        .collect();
    // The newest process comes first, and so does its last file.
    ids.sort_unstable_by(|a, b| b.cmp(a));
    for pid in ids {
        // A process may end, or belong to another user.
        let Ok(files) = proc.fd(pid) else { continue };
        let mut name = None;
        for (fd, link) in files.into_iter().rev() {
            let target = link.as_os_str().as_bytes();
            let inode = target
                .strip_prefix(b"socket:[")
                .and_then(|t| t.strip_suffix(b"]"));
            let Some(inode) = inode.and_then(|n| bu_netcfg::num(n).ok()) else {
                continue;
            };
            let name = name
                .get_or_insert_with(|| proc.stat(pid).map(|s| s.comm.to_vec()).unwrap_or_default());
            let list = map.entry(inode).or_default();
            if !list.is_empty() {
                list.push(b',')
            }
            list.extend(b"(\"");
            list.extend(&name[..]);
            list.extend(format!("\",pid={pid},fd={fd})").into_bytes())
        }
    }
    map
}

const ETHERNET: [(u32, &str); 4] = [(3, "*"), (0x800, "ip"), (0x806, "arp"), (0x86dd, "ipv6")];
pub(crate) fn ethernet_number(name: &[u8]) -> Option<u32> {
    ETHERNET
        .iter()
        .find(|p| p.1.as_bytes() == name)
        .map(|p| p.0)
}
/// The netlink(7) protocols, as ss(8) names them.
const NETLINK: [(u32, &str); 9] = [
    (0, "rtnl"),
    (4, "tcpdiag"),
    (5, "nflog"),
    (6, "xfrm"),
    (9, "audit"),
    (10, "fiblookup"),
    (12, "nft"),
    (15, "uevent"),
    (16, "genl"),
];
pub(crate) fn netlink_number(name: &[u8]) -> Option<u32> {
    NETLINK.iter().find(|p| p.1.as_bytes() == name).map(|p| p.0)
}

/// How rows are written.
struct Show<'a> {
    net: &'a mut Net,
    interfaces: Vec<(u32, Vec<u8>)>,
    owners: HashMap<u32, Vec<u8>>,
    services: Services,
    protocols: Vec<u8>,
    /// The paths of the control groups seen so far.
    groups: HashMap<u64, String>,
    numeric: bool,
    resolve: bool,
    timer: bool,
    extended: bool,
    memory: bool,
    info: bool,
    tos: bool,
    cgroup: bool,
    options: bool,
    oneline: bool,
}
impl Show<'_> {
    fn row(&mut self, s: &Socket) -> Row {
        let mut row = Row::default();
        row[Column::Kind as usize] = s.kind.name().into();
        let state = STATES.get(s.state as usize).unwrap_or(&STATES[0]);
        row[Column::State as usize] = (*state).into();
        row[Column::Received as usize] = format!("{:<6}", s.received).into();
        row[Column::Sent as usize] = format!("{:<6}", s.sent).into();
        let (local, port) = self.end(s, &s.local);
        row[Column::Local as usize] = local;
        row[Column::LocalPort as usize] = port;
        let (peer, port) = self.end(s, &s.peer);
        row[Column::Peer as usize] = peer;
        row[Column::PeerPort as usize] = port;
        if let Some(list) = self.owners.get(&s.inode).filter(|_| s.inode != 0) {
            row[Column::Process as usize] = [b" users:(", &list[..], b")"].concat()
        }
        row[Column::More as usize] = self.more(s);
        row
    }
    fn interface(&self, index: u32) -> Vec<u8> {
        let found = self.interfaces.iter().find(|i| i.0 == index);
        found.map_or_else(|| format!("if{index}").into(), |i| i.1.clone())
    }
    /// An address, and a port with the mark that sets it apart.
    fn end(&self, s: &Socket, end: &End) -> (Vec<u8>, Vec<u8>) {
        match end {
            End::Inet(ip, port) => {
                let name = Some(*ip)
                    .filter(|_| self.resolve)
                    .and_then(|ip| self.net.host_name(ip.to_canonical()));
                let mut address = match (ip, name) {
                    (_, Some(name)) => name,
                    // This one takes connections over either IP version.
                    _ if ip.is_ipv6() && ip.is_unspecified() && s.only6 == Some(0) => b"*".into(),
                    _ if ip.is_ipv6() => format!("[{}]", bu_inet::presentation(*ip)).into(),
                    _ => ip.to_string().into(),
                };
                if s.interface != 0 && std::ptr::eq(end, &s.local) {
                    address.push(b'%');
                    address.extend(self.interface(s.interface))
                }
                (address, [b":", &self.port(s.kind, *port)[..]].concat())
            }
            End::Unix(name, inode) => {
                let name = if name.is_empty() {
                    b"*".to_vec()
                } else {
                    name.clone()
                };
                let shown = name
                    .iter()
                    .map(|&b| if b == 0 { b'@' } else { b })
                    .collect();
                (shown, format!(" {inode}").into())
            }
            End::Packet(protocol, index) => {
                let known = ETHERNET.iter().find(|p| p.0 == *protocol);
                let name = match known.filter(|p| !self.numeric || p.0 == 3) {
                    Some(p) => p.1.into(),
                    None => format!("[{protocol}]").into(),
                };
                let port = if *index == 0 {
                    b"*".into()
                } else {
                    self.interface(*index)
                };
                (name, [b":", &port[..]].concat())
            }
            End::Netlink(protocol, port) => {
                let known = NETLINK
                    .iter()
                    .find(|p| p.0 == *protocol)
                    .filter(|_| !self.numeric);
                let name = known.map_or_else(|| protocol.to_string(), |p| p.1.into());
                let comm = bu_proc::Proc::new(&self.net.root)
                    .stat(*port)
                    .map(|s| s.comm.to_vec());
                let port = match comm {
                    _ if self.numeric => port.to_string().into(),
                    _ if *port == 0 => b"kernel".into(),
                    Ok(name) => [&name[..], format!("/{port}").as_bytes()].concat(),
                    Err(_) => port.to_string().into(),
                };
                (name.into(), [b":", &port[..]].concat())
            }
            End::None => (vec![], b"*".into()),
        }
    }
    fn port(&self, kind: Kind, port: u16) -> Vec<u8> {
        if port == 0 {
            return b"*".into();
        }
        let name = match kind {
            _ if self.numeric => None,
            Kind::Tcp => self.services.name(port, "tcp"),
            Kind::Udp => self.services.name(port, "udp"),
            // A raw socket's port is its protocol.
            _ => lines(&self.protocols).find_map(|line| {
                let mut f = bu_inet::fields(line);
                let name = f.next()?;
                (f.next()? == port.to_string().as_bytes()).then(|| name.into())
            }),
        };
        name.unwrap_or_else(|| port.to_string().into())
    }
    fn group(&mut self, id: u64) -> String {
        let net = &mut *self.net;
        self.groups
            .entry(id)
            .or_insert_with(|| {
                net.cgroup(id)
                    .unwrap_or_else(|| format!("unreachable:{id:x}"))
            })
            .clone()
    }
    fn more(&mut self, s: &Socket) -> Vec<u8> {
        let memory = s
            .memory
            .as_ref()
            .filter(|_| self.memory)
            .map(|m| detail::memory(m));
        let memory = memory.unwrap_or_default();
        if s.kind as u16 & INET == 0 {
            return self.local_more(s, memory).into();
        }
        let mut text = String::new();
        if self.timer {
            text += &detail::timer(s)
        }
        // The table of raw sockets has no more to say.
        if self.extended && s.kind != Kind::Raw {
            if s.user != 0 {
                text += &format!(" uid:{}", s.user)
            }
            text += &format!(" ino:{}", s.inode);
            if let Some(c) = s.cookie {
                text += &format!(" sk:{c:x}")
            }
            if s.mark != 0 {
                text += &format!(" fwmark:{:#x}", s.mark)
            }
            if let Some(id) = s.cgroup {
                text += &format!(" cgroup:{}", self.group(id))
            }
            if let Some(n) = s.only6 {
                text += &format!(" v6only:{n}")
            }
            text += s.shutdown.map_or("", detail::arrow)
        }
        if self.tos {
            for (name, n) in [
                ("tos", s.tos.map(u32::from)),
                ("tclass", s.class.map(u32::from)),
                ("class_id", s.class_id),
            ] {
                if let Some(n) = n {
                    text += &format!(" {name}:{}", detail::hexadecimal(n))
                }
            }
        }
        if let Some(id) = s.cgroup.filter(|_| self.cgroup) {
            text += &format!(" cgroup:{}", self.group(id))
        }
        let line = if self.oneline { "" } else { "\n\t" };
        if let Some(o) = s.options.as_ref().filter(|_| self.options) {
            text += if self.oneline { " " } else { line };
            text += &detail::options(o)
        }
        let info = s.info.as_ref().filter(|_| self.info);
        if memory.is_empty() && info.is_none() {
            return text.into();
        }
        text += line;
        text += &memory;
        let mut out = text.into_bytes();
        if let Some(i) = info {
            out.extend(detail::tcp(
                i,
                s.control.as_deref(),
                self.timer,
                self.numeric,
            ))
        }
        out
    }
    /// The details of a Unix or packet socket.
    fn local_more(&self, s: &Socket, mut text: String) -> String {
        if !self.extended || s.kind == Kind::Netlink {
            return text;
        }
        if s.kind as u16 & PACKET != 0 {
            return format!("{text} ino:{}", s.inode);
        }
        text += s.shutdown.map_or("", detail::arrow);
        if let Some((inode, device)) = s.file {
            text += &format!(" ino:{inode} dev:{}/{}", device >> 20, device & 0xfffff)
        }
        if let Some(list) = &s.waiting {
            text += " peers:";
            for inode in list {
                text += &format!(" {inode}")
            }
        }
        text
    }
}

/// The -s table, from the sockstat, sockstat6, and snmp files of
/// proc_pid_net(5).
fn summary(net: &Net, w: &mut dyn Write) -> Result<()> {
    let read = |name: &str| optional(net.root.join("proc/net").join(name)).unwrap_or_default();
    let (v4, v6, snmp) = (read("sockstat"), read("sockstat6"), read("snmp"));
    let stat = |data: &[u8], row: &str, key: &str| -> Option<u32> {
        let line = lines(data).find(|l| l.starts_with(row.as_bytes()))?;
        let mut words = fields(line).skip_while(|w| *w != key.as_bytes());
        words.next()?;
        bu_netcfg::num(words.next()?).ok()
    };
    // Two rows of snmp start with Tcp:, the names and then the numbers.
    let tcp: Vec<Vec<&[u8]>> = lines(&snmp)
        .filter(|l| l.starts_with(b"Tcp:"))
        .map(|l| fields(l).collect())
        .collect();
    let established = match &tcp[..] {
        [names, numbers, ..] => {
            let at = names.iter().position(|n| *n == b"CurrEstab");
            at.and_then(|i| bu_netcfg::num(numbers.get(i)?).ok())
        }
        _ => None,
    };
    // A kernel without those files still has the sockets themselves.
    let count = |kind: Kind, name: &str, state: Option<u8>| -> u32 {
        let list = sock::count(net, kind, name, state);
        list.unwrap_or(0)
    };
    let row = |label: &str, kind: Kind, name: &str| {
        let four =
            stat(&v4, &format!("{label}:"), "inuse").unwrap_or_else(|| count(kind, name, None));
        let six = stat(&v6, &format!("{label}6:"), "inuse")
            .unwrap_or_else(|| count(kind, &format!("{name}6"), None));
        (four, six)
    };
    let raw = row("RAW", Kind::Raw, "raw");
    let udp = row("UDP", Kind::Udp, "udp");
    let tcp = row("TCP", Kind::Tcp, "tcp");
    let inet = (raw.0 + udp.0 + tcp.0, raw.1 + udp.1 + tcp.1);
    let fragments = (
        stat(&v4, "FRAG:", "inuse").unwrap_or(0),
        stat(&v6, "FRAG6:", "inuse").unwrap_or(0),
    );
    let state = |n: u8| count(Kind::Tcp, "tcp", Some(n)) + count(Kind::Tcp, "tcp6", Some(n));
    let established = established.unwrap_or_else(|| state(1));
    let waiting = stat(&v4, "TCP:", "tw").unwrap_or_else(|| state(6));
    let orphans = stat(&v4, "TCP:", "orphan").unwrap_or(0);
    let allocated = stat(&v4, "TCP:", "alloc").unwrap_or(tcp.0 + tcp.1) + waiting;
    let closed = allocated.saturating_sub(tcp.0 + tcp.1);
    let total = stat(&v4, "sockets:", "used").unwrap_or(inet.0 + inet.1);
    writeln!(
        w,
        "Total: {total}\nTCP:   {allocated} (estab {established}, closed {closed}, orphaned {orphans}, timewait {waiting})\n\nTransport Total     IP        IPv6"
    )?;
    for (label, (four, six)) in [
        ("RAW", raw),
        ("UDP", udp),
        ("TCP", tcp),
        ("INET", inet),
        ("FRAG", fragments),
    ] {
        writeln!(w, "{label}\t  {:<10}{four:<10}{six:<9}", four + six)?
    }
    writeln!(w)
}
