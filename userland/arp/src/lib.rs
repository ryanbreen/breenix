#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::io::Write;
const HELP: &str = "Usage: arp [-an] [-i IFACE] [ADDRESS]
       arp -d ADDRESS [-i IFACE]
Inspect the IPv4 neighbour cache. Use -a for one sentence per entry,
-n for numeric addresses, and -d to remove a mapping.";
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("arp", env!("CARGO_PKG_VERSION"), HELP, args, run)
}
/// arp(8): the cache holds Ethernet entries only, the default type.
fn hardware(kind: &[u8]) -> Result<()> {
    if kind == b"ether" {
        return Ok(());
    }
    Err(refuse(
        [b"arp: ", kind, b": unknown hardware type.\n"].concat(),
        255,
    ))
}
fn run(n: &mut Net, a: Args, w: &mut dyn Write) -> Result<()> {
    let (mut all, mut numeric, mut del, mut dev, mut host) = (false, false, false, None, None);
    let mut args = a.iter().copied();
    while let Some(s) = args.next() {
        match s {
            b"-i" | b"--device" => dev = Some(name(args.next().ok_or_else(invalid)?)?),
            b"-H" | b"--hw-type" | b"-t" => hardware(args.next().ok_or_else(invalid)?)?,
            _ if s.starts_with(b"--hw-type=") => hardware(&s[10..])?,
            b"-d" | b"--delete" => del = true,
            b"--numeric" => numeric = true,
            b"--display" => all = true,
            b"-a" | b"-n" | b"-an" | b"-na" | b"-e" => {
                all |= s.contains(&b'a');
                numeric |= s.contains(&b'n')
            }
            _ if host.is_none() => host = Some(ipv4(s)?),
            _ => return Err(invalid()),
        }
    }
    if del {
        return n.delete(host.ok_or_else(invalid)?, dev);
    }
    let names = if numeric {
        vec![]
    } else {
        optional(n.root.join("etc/hosts"))?
    };
    let mut header = true;
    for line in lines(&n.table("arp")?).skip(1) {
        let r = Neighbor::parse(line)?;
        if dev.is_some_and(|d| r.dev != d) || host.is_some_and(|h| r.ip != h) {
            continue;
        }
        let label = local_name(&names, r.ip);
        let complete = r.flags & 2 != 0;
        if all {
            w.write_all(label.unwrap_or(b"?"))?;
            write!(w, " ({}) at ", r.ip)?;
            if complete {
                w.write_all(r.mac)?;
                write!(w, " [ether]")?;
                if r.flags & 4 != 0 {
                    write!(w, " PERM")?
                }
            } else {
                write!(w, "<incomplete>")?
            }
            write!(w, " on ")?;
        } else {
            if header {
                writeln!(w,"Address                  HWtype  HWaddress           Flags Mask            Iface")?;
                header = false
            }
            padded(w, label.unwrap_or(r.ip.to_string().as_bytes()), 25)?;
            if complete {
                write!(w, "ether   ")?;
                padded(w, r.mac, 20)?;
                padded(w, if r.flags & 4 != 0 { b"CM" } else { b"C" }, 22)?;
            } else {
                padded(w, b"        (incomplete)", 50)?
            }
        }
        w.write_all(r.dev)?;
        writeln!(w)?;
    }
    Ok(())
}
