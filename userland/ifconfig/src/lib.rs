#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::{io::Write, net::IpAddr};
const HELP: &str = "Usage: ifconfig [-a] [IFACE]
       ifconfig IFACE [ADDRESS [netmask MASK]] [mtu N] [up|down]
List active interfaces or inspect one by name. Include down links with -a.
An IPv4 address brings the link up unless down is requested.";
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("ifconfig", env!("CARGO_PKG_VERSION"), HELP, args, run)
}
fn run(n: &mut Net, a: Args, w: &mut dyn Write) -> Result<()> {
    let all = a.first().copied() == Some(b"-a");
    let args = &a[usize::from(all)..];
    if let [dev, rest @ ..] = args {
        if !rest.is_empty() {
            return configure(n, name(dev)?, rest);
        }
    }
    let mut found = false;
    for d in sorted_devices(&n.table("dev")?)? {
        // Aliases have their own address ioctls but share device counters.
        let label = args.first().copied().unwrap_or(d.dev);
        if label.split(|&b| b == b':').next() != Some(d.dev) {
            continue;
        }
        let l = n.link(label)?;
        if label != d.dev && l.address.is_none() {
            continue;
        }
        if !all && args.is_empty() && l.flags & 1 == 0 {
            continue;
        }
        found = true;
        w.write_all(label)?;
        writeln!(
            w,
            ": flags={}<{}>  mtu {}",
            l.flags,
            flag_names(l.flags, false).join(","),
            l.mtu
        )?;
        if let Some(c) = l.address {
            write!(w, "        inet {}  netmask {}", c.address(), c.netmask())?;
            if l.flags & 2 != 0 {
                write!(w, "  broadcast {}", c.broadcast().ok_or_else(invalid)?)?
            }
            writeln!(w)?;
        }
        for (ip, len, scope) in n.v6(label)? {
            let tag = match scope {
                16 => "host",
                32 => "link",
                64 => "site",
                _ => "global",
            };
            writeln!(
                w,
                "        inet6 {ip}  prefixlen {len}  scopeid {scope:#x}<{tag}>"
            )?;
        }
        if l.kind == 772 {
            writeln!(w, "        loop  txqueuelen {}  (Local Loopback)", l.queue)?
        } else {
            write!(w, "        ether ")?;
            w.write_all(&l.mac)?;
            writeln!(w, "  txqueuelen {}  (Ethernet)", l.queue)?
        }
        let c = d.counters;
        writeln!(
            w,
            "        RX packets {}  bytes {} ({})",
            c[1],
            c[0],
            size(c[0])
        )?;
        writeln!(
            w,
            "        RX errors {}  dropped {}  overruns {}  frame {}",
            c[2], c[3], c[4], c[5]
        )?;
        writeln!(
            w,
            "        TX packets {}  bytes {} ({})",
            c[9],
            c[8],
            size(c[8])
        )?;
        writeln!(
            w,
            "        TX errors {}  dropped {} overruns {}  carrier {}  collisions {}\n",
            c[10], c[11], c[12], c[14], c[13]
        )?;
    }
    if let (false, Some(dev)) = (found, args.first()) {
        return Err(refuse(
            [dev, b": error fetching interface information: Device not found\n".as_slice()].concat(),
            1,
        ));
    }
    Ok(())
}
fn size(n: u64) -> String {
    let mut v = n as u128 * 10;
    let mut units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"].into_iter();
    let mut u = units.next().unwrap();
    while v >= 10240 {
        v /= 1024;
        u = units.next().unwrap()
    }
    format!("{}.{} {u}", v / 10, v % 10)
}
fn configure(n: &mut Net, dev: &[u8], a: Args) -> Result<()> {
    let (mut ip, mut mask, mut up, mut mtu) = (None, None, None, None);
    let mut args = a.iter().copied();
    while let Some(s) = args.next() {
        match s {
            b"inet" => (),
            b"up" | b"down" => up = Some(s == b"up"),
            b"mtu" => mtu = Some(num(args.next().ok_or_else(invalid)?)?),
            b"netmask" => {
                let raw = args.next().ok_or_else(invalid)?;
                mask = Some(if raw.starts_with(b"0x") {
                    hex(raw)?.into()
                } else {
                    ipv4(raw)?
                })
            }
            _ if ip.is_none() && s != b"default" => {
                let c = prefix(s)?;
                let (IpAddr::V4(v), IpAddr::V4(m)) = (c.address(), c.netmask()) else {
                    return Err(invalid());
                };
                ip = Some(v);
                if s.contains(&b'/') {
                    mask = Some(m)
                }
            }
            _ => return Err(invalid()),
        }
    }
    if let Some(v) = ip {
        if mask.is_some_and(|m| bu_inet::Cidr::from_netmask(v, m).is_none()) {
            return Err(invalid());
        }
        n.set_address(dev, v, mask)?;
        up.get_or_insert(true);
    } else if let Some(m) = mask {
        bu_inet::Cidr::from_netmask(std::net::Ipv4Addr::UNSPECIFIED, m).ok_or_else(invalid)?;
        n.set_mask(dev, m)?;
    } else if up.is_none() && mtu.is_none() {
        return Err(invalid());
    }
    if let Some(m) = mtu {
        n.mtu(dev, m)?
    }
    if let Some(on) = up {
        n.up(dev, on)?
    }
    Ok(())
}
