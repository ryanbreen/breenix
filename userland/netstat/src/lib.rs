#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};
const HELP: &str = "Usage: netstat [-tulpna] | -r [-n] | -i [-a] | -s [-tu]
Show Internet sockets. Select TCP (-t), UDP (-u), listeners (-l), or all
states (-a). Include process names with -p and use numbers with -n.
Use -r for routes, -i for interfaces, and -s for protocol counters.";
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("netstat", env!("CARGO_PKG_VERSION"), HELP, args, run)
}
fn run(n: &mut Net, a: Args, w: &mut dyn Write) -> Result<()> {
    let mut f = [false; 256];
    // -A inet (the one family family() accepts) leaves out IPv6 sockets.
    let mut inet = false;
    let mut words = a.iter().copied();
    while let Some(s) = words.next() {
        let flags: &[u8] = match s {
            b"-A" | b"--protocol" => {
                family(words.next().ok_or_else(invalid)?)?;
                inet = true;
                continue;
            }
            _ if s.starts_with(b"--protocol=") => {
                family(&s[11..])?;
                inet = true;
                continue;
            }
            _ if s.len() > 2 && s.starts_with(b"-A") => {
                family(&s[2..])?;
                inet = true;
                continue;
            }
            b"--tcp" => b"t",
            b"--udp" => b"u",
            b"--listening" => b"l",
            b"--program" => b"p",
            b"--numeric" => b"n",
            b"--all" => b"a",
            b"--route" => b"r",
            b"--interfaces" => b"i",
            b"--statistics" => b"s",
            [b'-', rest @ ..] if !rest.is_empty() => rest,
            _ => return Err(invalid()),
        };
        for &c in flags {
            if !b"tulpnaris".contains(&c) {
                return Err(invalid());
            }
            f[c as usize] = true;
        }
    }
    let has = |b: u8| f[b as usize];
    if [b'r', b'i', b's'].into_iter().filter(|&c| has(c)).count() > 1 {
        return Err(invalid());
    }
    if has(b'r') {
        return routes(n, has(b'n'), true, w);
    }
    let (all, t, u) = (has(b'a'), has(b't'), has(b'u'));
    if has(b'i') {
        writeln!(
            w,
            "Kernel Interface table\nIface             MTU    RX-OK RX-ERR RX-DRP RX-OVR    TX-OK TX-ERR TX-DRP TX-OVR Flg"
        )?;
        for d in sorted_devices(&n.table("dev")?)? {
            let l = n.link(d.dev)?;
            if !all && l.flags & 1 == 0 {
                continue;
            }
            padded(w, d.dev, 15)?;
            let c = d.counters;
            write!(
                w,
                "{:6} {:8} {:6} {:6} {:<7} {:7} {:6} {:6} {:6} ",
                l.mtu, c[1], c[2], c[3], c[4], c[9], c[10], c[11], c[12]
            )?;
            for (bit, s) in [
                (2, "B"),
                (8, "L"),
                (4096, "M"),
                (128, "O"),
                (16, "P"),
                (64, "R"),
                (1, "U"),
            ] {
                if l.flags & bit != 0 {
                    write!(w, "{s}")?
                }
            }
            writeln!(w)?;
        }
        return Ok(());
    }
    if has(b's') {
        return counters(n, t, u, w);
    }
    let listen = has(b'l');
    let owners = if has(b'p') {
        owners(n)?
    } else {
        HashMap::new()
    };
    let services = if has(b'n') {
        vec![]
    } else {
        optional(n.root.join("etc/services"))?
    };
    let names = if has(b'n') {
        vec![]
    } else {
        optional(n.root.join("etc/hosts"))?
    };
    let mode = if all {
        "servers and established"
    } else if listen {
        "only servers"
    } else {
        "w/o servers"
    };
    writeln!(w, "Active Internet connections ({mode})")?;
    write!(
        w,
        "Proto Recv-Q Send-Q Local Address           Foreign Address         State      "
    )?;
    if has(b'p') {
        write!(w, " PID/Program name    ")?
    }
    writeln!(w)?;
    for proto in ["tcp", "tcp6", "udp", "udp6"] {
        let tcp = proto.starts_with('t');
        if ((t || u) && !(if tcp { t } else { u })) || (inet && proto.ends_with('6')) {
            continue;
        }
        let data = match n.table(proto) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && proto.ends_with('6') => continue,
            r => r?,
        };
        for line in lines(&data).skip(1) {
            let f: Vec<_> = fields(line).take(10).collect();
            if f.len() != 10 {
                return Err(invalid());
            }
            let state = hex(f[3])? as usize;
            let server = if tcp { state == 10 } else { state == 7 };
            if !all && listen != server {
                continue;
            }
            let (send, recv) = split(f[4])?;
            write!(w, "{proto:<5} {:6} {:6} ", hex(recv)?, hex(send)?)?;
            for addr in &f[1..3] {
                let label = endpoint(addr, &proto[..3], &services, &names)?;
                padded(w, &label, 24)?;
            }
            let label = if !tcp && server {
                ""
            } else {
                STATES.get(state).copied().unwrap_or("UNKNOWN")
            };
            write!(w, "{label:<11}")?;
            if has(b'p') {
                write!(w, " ")?;
                let ino: u64 = num(f[9])?;
                // The column is 20 wide, as its heading is.
                padded(w, owners.get(&ino).map_or(&b"-"[..], Vec::as_slice), 20)?
            }
            writeln!(w)?;
        }
    }
    Ok(())
}
const STATES: [&str; 12] = [
    "UNKNOWN",
    "ESTABLISHED",
    "SYN_SENT",
    "SYN_RECV",
    "FIN_WAIT1",
    "FIN_WAIT2",
    "TIME_WAIT",
    "CLOSE",
    "CLOSE_WAIT",
    "LAST_ACK",
    "LISTEN",
    "CLOSING",
];
fn split(b: &[u8]) -> Result<(&[u8], &[u8])> {
    let i = b.iter().position(|&x| x == b':').ok_or_else(invalid)?;
    Ok((&b[..i], &b[i + 1..]))
}
fn endpoint(b: &[u8], proto: &str, services: &[u8], names: &[u8]) -> Result<Vec<u8>> {
    let (a, p) = split(b)?;
    let ip = match a.len() {
        8 => IpAddr::V4(Ipv4Addr::from(hex(a)?.to_ne_bytes())),
        32 => {
            let mut v = [0u8; 16];
            for (i, word) in a.chunks_exact(8).enumerate() {
                v[4 * i..4 * i + 4].copy_from_slice(&hex(word)?.to_ne_bytes())
            }
            IpAddr::V6(Ipv6Addr::from(v))
        }
        _ => return Err(invalid()),
    };
    let port = u16::try_from(hex(p)?).map_err(|_| invalid())?;
    let mut s = ip.to_string().into_bytes();
    if let IpAddr::V4(addr) = ip {
        if let Some(name) = local_name(names, addr) {
            s = name.to_vec()
        }
    }
    s.push(b':');
    if port == 0 {
        s.push(b'*');
        return Ok(s);
    }
    let key = format!("{port}/{proto}");
    for line in lines(services) {
        let mut f = bu_inet::fields(line);
        if let (Some(name), Some(k)) = (f.next(), f.next()) {
            if k == key.as_bytes() {
                s.extend_from_slice(name);
                return Ok(s);
            }
        }
    }
    write!(s, "{port}")?;
    Ok(s)
}
fn owners(n: &Net) -> Result<HashMap<u64, Vec<u8>>> {
    let root = bu_proc::Proc::new(&n.root).procfs();
    let mut out = HashMap::new();
    for entry in fs::read_dir(root)?.flatten() {
        let Ok(pid) = num::<u32>(entry.file_name().as_encoded_bytes()) else {
            continue;
        };
        let Ok(dir) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let Ok(comm) = read(entry.path().join("comm")) else {
            continue;
        };
        let mut label = format!("{pid}/").into_bytes();
        label.extend(comm.strip_suffix(b"\n").unwrap_or(&comm).iter().take(256));
        for file in dir.flatten() {
            let target = if n.fixture() {
                read(file.path())?
            } else {
                let Ok(link) = fs::read_link(file.path()) else {
                    continue;
                };
                link.as_os_str().as_encoded_bytes().to_vec()
            };
            if let Some(s) = target
                .strip_prefix(b"socket:[")
                .and_then(|s| s.strip_suffix(b"]"))
            {
                if out.len() >= 65536 {
                    return Err(io::Error::other("too many socket owners"));
                }
                out.entry(num::<u64>(s)?).or_insert_with(|| label.clone());
            }
        }
    }
    Ok(out)
}
fn counters(n: &Net, tcp: bool, udp: bool, w: &mut dyn Write) -> Result<()> {
    let data = n.table("snmp")?;
    let mut rows = lines(&data);
    while let Some(row) = rows.next() {
        let mut keys = fields(row);
        let mut values = fields(rows.next().ok_or_else(invalid)?);
        let proto = keys.next().ok_or_else(invalid)?;
        if values.next() != Some(proto) {
            return Err(invalid());
        }
        if (tcp || udp) && !(tcp && proto == b"Tcp:" || udp && proto == b"Udp:") {
            continue;
        }
        w.write_all(proto)?;
        writeln!(w)?;
        for k in keys {
            let v: i128 = num(values.next().ok_or_else(invalid)?)?;
            let label = match k {
                b"ActiveOpens" => "active connection openings",
                b"PassiveOpens" => "passive connection openings",
                b"AttemptFails" => "failed connection attempts",
                b"EstabResets" => "connection resets received",
                b"CurrEstab" => "connections established",
                b"InSegs" => "segments received",
                b"OutSegs" => "segments sent out",
                b"RetransSegs" => "segments retransmitted",
                b"InErrs" if proto == b"Tcp:" => "bad segments received",
                b"OutRsts" => "resets sent",
                b"InDatagrams" => "packets received",
                b"NoPorts" => "packets to unknown port received",
                b"InErrors" if proto == b"Icmp:" => "input ICMP message failed",
                b"InDiscards" => "incoming packets discarded",
                b"InErrors" => "packet receive errors",
                b"OutDatagrams" => "packets sent",
                b"RcvbufErrors" => "receive buffer errors",
                b"SndbufErrors" => "send buffer errors",
                b"InReceives" => "total packets received",
                b"InDelivers" => "incoming packets delivered",
                b"OutRequests" => "requests sent out",
                b"ForwDatagrams" => "forwarded",
                b"InMsgs" => "ICMP messages received",
                b"OutMsgs" => "ICMP messages sent",
                _ => continue,
            };
            writeln!(w, "    {v} {label}")?;
        }
        if values.next().is_some() {
            return Err(invalid());
        }
    }
    Ok(())
}
