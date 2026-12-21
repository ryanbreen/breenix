//! ip(8) and the address, link, route, and neighbour manuals.
#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::io::{self, IsTerminal, Write};
const HELP: &str = "Usage: ip [-4] [-br] [-j] [-c[=WHEN]] OBJECT [COMMAND]
  addr [show] [dev IFACE] [up]      List interface addresses
  link [show] [dev IFACE]           List links
  link set [dev] IFACE up|down      Change link state
  route [show] [dev IFACE]          List IPv4 routes
  route add PREFIX [via IP] [dev IFACE] [metric N]
  neigh [show] [dev IFACE]          List IPv4 neighbours
Select IPv4 with -4, brief rows with -br, JSON with -j, or colour with -c.
WHEN may be always, auto, or never. JSON disables colour.";
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("ip", env!("CARGO_PKG_VERSION"), HELP, args, run)
}
#[derive(Default)]
struct View<'a> {
    brief: bool,
    json: bool,
    color: bool,
    v4: bool,
    up: bool,
    dev: Option<&'a [u8]>,
    comma: bool,
}
fn run(n: &mut Net, mut a: Args, w: &mut dyn Write) -> Result<()> {
    let mut v = View::default();
    while let Some((&arg, rest)) = a.split_first() {
        match arg {
            b"-4" => v.v4 = true,
            b"-br" | b"-brief" | b"--brief" => v.brief = true,
            b"-j" | b"-json" => v.json = true,
            b"-c" | b"-color" | b"-c=always" | b"-color=always" => v.color = true,
            b"-c=never" | b"-color=never" => v.color = false,
            b"-c=auto" | b"-color=auto" => v.color = io::stdout().is_terminal(),
            _ => break,
        }
        a = rest;
    }
    let (&obj, mut a) = a.split_first().ok_or_else(invalid)?;
    if obj.is_empty() {
        return Err(invalid());
    }
    let link = b"link".starts_with(obj);
    let addr = b"address".starts_with(obj);
    let route = b"route".starts_with(obj);
    if !link && !addr && !route && !b"neighbor".starts_with(obj) && !b"neighbour".starts_with(obj) {
        return Err(invalid());
    }
    if route && matches!(a.first().copied(), Some(b"add" | b"del" | b"delete")) {
        return route_change(n, a[0] == b"add", true, &a[1..]);
    }
    if link && a.first().copied() == Some(b"set") {
        let mut words = a[1..].iter().copied();
        let (mut dev, mut up, mut mtu) = (None, None, None);
        while let Some(word) = words.next() {
            match word {
                b"up" | b"down" if up.is_none() => up = Some(word == b"up"),
                b"mtu" if mtu.is_none() => mtu = Some(num(words.next().ok_or_else(invalid)?)?),
                b"dev" if dev.is_none() => dev = Some(name(words.next().ok_or_else(invalid)?)?),
                b"up" | b"down" | b"mtu" | b"dev" => return Err(invalid()),
                d if dev.is_none() => dev = Some(name(d)?),
                _ => return Err(invalid()),
            }
        }
        let dev = dev.ok_or_else(invalid)?;
        if let Some(m) = mtu {
            n.mtu(dev, m)?
        }
        if let Some(on) = up {
            return n.up(dev, on);
        }
        return mtu.map(|_| ()).ok_or_else(invalid);
    }
    if matches!(
        a.first().copied(),
        Some(b"s" | b"sh" | b"sho" | b"show" | b"list" | b"ls")
    ) {
        a = &a[1..]
    }
    let mut it = a.iter().copied();
    while let Some(s) = it.next() {
        match s {
            b"up" if link || addr => v.up = true,
            b"dev" if v.dev.is_none() => v.dev = Some(name(it.next().ok_or_else(invalid)?)?),
            _ if v.dev.is_none() && (link || addr) => v.dev = Some(name(s)?),
            _ => return Err(invalid()),
        }
    }
    if v.json {
        write!(w, "[")?
    }
    if link || addr {
        v.links(n, addr, w)?
    } else if route {
        v.routes(n, w)?
    } else {
        v.neighbors(n, w)?
    }
    if v.json {
        writeln!(w, "]")?
    }
    Ok(())
}
// Escape JSON syntax without decoding or replacing interface bytes.
fn quoted(w: &mut dyn Write, s: &[u8]) -> Result<()> {
    write!(w, "\"")?;
    for &b in s {
        match b {
            b'"' | b'\\' => w.write_all(&[b'\\', b])?,
            0..=31 => write!(w, "\\u{b:04x}")?,
            _ => w.write_all(&[b])?,
        }
    }
    write!(w, "\"")
}
impl View<'_> {
    fn begin(&mut self, w: &mut dyn Write) -> Result<()> {
        if self.comma {
            write!(w, ",")?
        }
        self.comma = true;
        write!(w, "{{")
    }
    fn paint(&self, w: &mut dyn Write, code: u8, s: &[u8]) -> Result<()> {
        if self.color {
            write!(w, "\x1b[{code}m")?
        }
        w.write_all(s)?;
        if self.color {
            write!(w, "\x1b[0m")?
        }
        Ok(())
    }
    fn links(&mut self, n: &Net, addr: bool, w: &mut dyn Write) -> Result<()> {
        let mut found = false;
        for row in lines(&n.table("dev")?).skip(2) {
            let d = Device::parse(row)?.dev;
            if self.dev.is_some_and(|x| x != d) {
                continue;
            }
            found = true;
            let l = n.link(d)?;
            if self.up && l.flags & 1 == 0 {
                continue;
            }
            let loopback = l.flags & 8 != 0;
            let state = if l.flags & 1 == 0 {
                "DOWN"
            } else if loopback {
                "UNKNOWN"
            } else if l.flags & 64 != 0 {
                "UP"
            } else {
                "DOWN"
            };
            let kind = if loopback { "loopback" } else { "ether" };
            let qdisc = if loopback || l.queue == 0 {
                "noqueue"
            } else {
                "fq_codel"
            };
            let flags = flag_names(l.flags, true);
            let mut addresses = vec![];
            if addr {
                if let Some(c) = l.address {
                    addresses.push((
                        c.address(),
                        c.prefix_len() as u32,
                        if loopback { "host" } else { "global" },
                    ))
                }
                if !self.v4 {
                    for (ip, len, scope) in n.v6(d)? {
                        addresses.push((
                            ip.into(),
                            len,
                            match scope {
                                16 => "host",
                                32 => "link",
                                _ => "global",
                            },
                        ))
                    }
                }
                if self.v4 && addresses.is_empty() {
                    continue;
                }
            }
            let brd = if loopback {
                "00:00:00:00:00:00"
            } else {
                "ff:ff:ff:ff:ff:ff"
            };
            if self.json {
                self.begin(w)?;
                if !self.brief {
                    write!(w, "\"ifindex\":{},", l.index)?
                }
                write!(w, "\"ifname\":")?;
                quoted(w, d)?;
                if !self.brief || !addr {
                    write!(w, ",\"flags\":[")?;
                    for (i, s) in flags.iter().enumerate() {
                        if i > 0 {
                            write!(w, ",")?
                        }
                        quoted(w, s.as_bytes())?
                    }
                    write!(w, "]")?;
                }
                if !self.brief {
                    write!(w, ",\"mtu\":{},\"qdisc\":\"{qdisc}\"", l.mtu)?;
                }
                write!(w, ",\"operstate\":\"{state}\"")?;
                if !self.brief {
                    if !addr {
                        write!(w, ",\"linkmode\":\"DEFAULT\"")?
                    }
                    write!(w, ",\"group\":\"default\"")?;
                    if l.queue != 0 {
                        write!(w, ",\"txqlen\":{}", l.queue)?
                    }
                }
                if !addr && self.brief {
                    write!(w, ",\"address\":")?;
                    quoted(w, &l.mac)?
                } else if !self.brief && (!addr || !self.v4) {
                    write!(w, ",\"link_type\":\"{kind}\",\"address\":")?;
                    quoted(w, &l.mac)?;
                    write!(w, ",\"broadcast\":\"{brd}\"")?;
                }
                if addr {
                    write!(w, ",\"addr_info\":[")?
                }
            } else if self.brief {
                self.paint(w, 36, d)?;
                padded(w, b"", 17 - d.len())?;
                if state == "UNKNOWN" {
                    write!(w, "{state}")?
                } else {
                    self.paint(w, if state == "UP" { 32 } else { 31 }, state.as_bytes())?
                }
                padded(w, b"", 15 - state.len())?;
                if !addr {
                    self.paint(w, 33, &l.mac)?;
                    write!(w, " <{}>", flags.join(","))?
                }
            } else {
                write!(w, "{}: ", l.index)?;
                self.paint(w, 36, &[d, b": "].concat())?;
                write!(
                    w,
                    "<{}> mtu {} qdisc {qdisc} state ",
                    flags.join(","),
                    l.mtu
                )?;
                if state == "UNKNOWN" {
                    write!(w, "{state}")?
                } else {
                    self.paint(w, if state == "UP" { 32 } else { 31 }, state.as_bytes())?
                }
                if !addr {
                    write!(w, " mode DEFAULT")?
                }
                write!(w, " group default")?;
                if l.queue != 0 {
                    write!(w, " qlen {}", l.queue)?
                }
                writeln!(w)?;
                if !addr || !self.v4 {
                    write!(w, "    link/{kind} ")?;
                    self.paint(w, 33, &l.mac)?;
                    write!(w, " brd ")?;
                    self.paint(w, 33, brd.as_bytes())?;
                    writeln!(w)?
                }
            }
            for (i, (ip, len, scope)) in addresses.iter().enumerate() {
                let family = if ip.is_ipv4() { "inet" } else { "inet6" };
                let broadcast = l
                    .address
                    .filter(|_| ip.is_ipv4() && l.flags & 2 != 0)
                    .and_then(|c| c.broadcast());
                if self.json {
                    if i > 0 {
                        write!(w, ",")?
                    }
                    write!(
                        w,
                        "{{\"family\":\"{family}\",\"local\":\"{ip}\",\"prefixlen\":{len}"
                    )?;
                    if !self.brief {
                        if let Some(b) = broadcast {
                            write!(w, ",\"broadcast\":\"{b}\"")?
                        }
                        write!(w, ",\"scope\":\"{scope}\"")?;
                        if ip.is_ipv4() {
                            write!(w, ",\"label\":")?;
                            quoted(w, d)?
                        }
                        write!(
                            w,
                            ",\"valid_life_time\":4294967295,\"preferred_life_time\":4294967295"
                        )?
                    }
                    write!(w, "}}")?;
                } else {
                    if !self.brief {
                        write!(w, "    {family} ")?
                    }
                    self.paint(
                        w,
                        if ip.is_ipv4() { 35 } else { 34 },
                        ip.to_string().as_bytes(),
                    )?;
                    write!(w, "/{len} ")?;
                    if !self.brief {
                        if let Some(b) = broadcast {
                            write!(w, "brd ")?;
                            self.paint(w, 35, b.to_string().as_bytes())?;
                            write!(w, " ")?
                        }
                        write!(w, "scope {scope}")?;
                        if ip.is_ipv4() {
                            write!(w, " ")?;
                            w.write_all(d)?
                        }
                        writeln!(w, "\n       valid_lft forever preferred_lft forever")?
                    }
                }
            }
            if self.json {
                if addr {
                    write!(w, "]")?
                }
                write!(w, "}}")?
            } else if self.brief {
                writeln!(w)?
            }
        }
        if let Some(dev) = self.dev.filter(|_| !found) {
            return Err(refuse(
                [b"Device \"", dev, b"\" does not exist.\n"].concat(),
                1,
            ));
        }
        Ok(())
    }
    fn routes(&mut self, n: &Net, w: &mut dyn Write) -> Result<()> {
        for line in lines(&n.table("route")?).skip(1) {
            let r = Route::parse(line)?;
            if self.dev.is_some_and(|d| d != r.dev) {
                continue;
            }
            // proc lacks provenance. Infer a connected route only on an exact subnet match.
            let source = if r.gateway.is_unspecified() && r.dest.prefix_len() != 0 {
                n.link(r.dev)
                    .ok()
                    .and_then(|l| l.address)
                    .filter(|a| {
                        a.network() == r.dest.address() && a.prefix_len() == r.dest.prefix_len()
                    })
                    .map(|a| a.address())
            } else {
                None
            };
            let dst = match r.dest.prefix_len() {
                0 => "default".into(),
                32 => r.dest.address().to_string(),
                len => format!("{}/{len}", r.dest.address()),
            };
            if self.json {
                self.begin(w)?;
                write!(w, "\"dst\":\"{dst}\"")?;
                if !r.gateway.is_unspecified() {
                    write!(w, ",\"gateway\":\"{}\"", r.gateway)?
                }
                write!(w, ",\"dev\":")?;
                quoted(w, r.dev)?;
                if let Some(ip) = source {
                    write!(
                        w,
                        ",\"protocol\":\"kernel\",\"scope\":\"link\",\"prefsrc\":\"{ip}\""
                    )?
                }
                if r.metric != 0 {
                    write!(w, ",\"metric\":{}", r.metric)?
                }
                write!(w, ",\"flags\":[]}}")?;
            } else {
                if r.dest.prefix_len() == 0 {
                    write!(w, "default")?
                } else {
                    self.paint(w, 35, dst.as_bytes())?
                }
                if !r.gateway.is_unspecified() {
                    write!(w, " via ")?;
                    self.paint(w, 35, r.gateway.to_string().as_bytes())?
                }
                write!(w, " dev ")?;
                self.paint(w, 36, r.dev)?;
                if let Some(ip) = source {
                    write!(w, " proto kernel scope link src ")?;
                    self.paint(w, 35, ip.to_string().as_bytes())?
                }
                if r.metric != 0 {
                    write!(w, " metric {}", r.metric)?
                }
                writeln!(w, " ")?;
            }
        }
        Ok(())
    }
    fn neighbors(&mut self, n: &Net, w: &mut dyn Write) -> Result<()> {
        for line in lines(&n.table("arp")?).skip(1) {
            let r = Neighbor::parse(line)?;
            if self.dev.is_some_and(|d| d != r.dev) {
                continue;
            }
            let state = if r.flags & 4 != 0 {
                "PERMANENT"
            } else if r.flags & 2 != 0 {
                "REACHABLE"
            } else {
                "INCOMPLETE"
            };
            if self.json {
                self.begin(w)?;
                write!(w, "\"dst\":\"{}\",\"dev\":", r.ip)?;
                quoted(w, r.dev)?;
                if r.flags & 2 != 0 {
                    write!(w, ",\"lladdr\":")?;
                    quoted(w, r.mac)?
                }
                write!(w, ",\"state\":[\"{state}\"]}}")?
            } else {
                self.paint(w, 35, r.ip.to_string().as_bytes())?;
                write!(w, " dev ")?;
                self.paint(w, 36, r.dev)?;
                if r.flags & 2 != 0 {
                    write!(w, " lladdr ")?;
                    self.paint(w, 33, r.mac)?
                }
                writeln!(w, " {state} ")?
            }
        }
        Ok(())
    }
}
