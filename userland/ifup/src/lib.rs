//! ifup(8) and interfaces(5). Resolve logical stanzas before changing a link.
#![forbid(unsafe_code)]
use bu_netcfg::*;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr as Ip},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

pub fn main(args: impl Iterator<Item = OsString>) -> ExitCode {
    dispatch(true, env!("CARGO_PKG_VERSION"), args)
}
pub fn dispatch(up: bool, version: &str, args: impl Iterator<Item = OsString>) -> ExitCode {
    let cmd = if up { "ifup" } else { "ifdown" };
    let help = format!(
        "Usage: {cmd} [-av] [--no-act] [-i FILE] [IFACE[=LOGICAL] ...]
{} interfaces using /etc/network/interfaces.
Use -a for {}, -v to trace actions, and -n or --no-act to preview them.
Use --state-dir=DIR for state, --force to ignore current state, and
--no-loopback to omit the implicit loopback stanza.",
        if up { "Configure" } else { "Deconfigure" },
        if up {
            "auto interfaces"
        } else {
            "configured interfaces"
        }
    );
    entry(cmd, version, &help, args, |n, a, _| run(n, a, up, cmd))
}

#[derive(Default)]
struct Stanza<'a> {
    logical: &'a [u8],
    method: &'a [u8],
    address: Option<&'a [u8]>,
    mask: Option<Ip>,
    gateway: Option<Ip>,
    metric: Option<u32>,
    mtu: Option<u32>,
    options: Vec<(&'a [u8], &'a [u8])>,
    hooks: Vec<(&'a [u8], &'a [u8])>,
}
#[derive(Default)]
struct Config<'a> {
    auto: Vec<&'a [u8]>,
    by_name: std::collections::BTreeMap<&'a [u8], Stanza<'a>>,
}
fn parse(data: &[u8], implicit: bool) -> Result<Config<'_>> {
    let mut config = Config::default();
    let mut current = None;
    for (i, l) in lines(data).enumerate() {
        if i >= 4096 {
            return Err(io::Error::other("too many configuration lines"));
        }
        if l.starts_with(b"#") {
            continue;
        }
        let mut f = fields(l);
        let key = f.next().ok_or_else(invalid)?;
        let rest = l[key.len()..].trim_ascii();
        match key {
            b"auto" | b"allow-auto" => {
                current = None;
                for d in f {
                    if config.auto.len() >= 4096 {
                        return Err(invalid());
                    }
                    config.auto.push(name(d)?)
                }
            }
            b"allow-hotplug" => current = None,
            b"iface" => {
                let d = name(f.next().ok_or_else(invalid)?)?;
                let family = f.next().ok_or_else(invalid)?;
                if family != b"inet" {
                    current = None;
                    continue;
                }
                let method = f.next().ok_or_else(invalid)?;
                if config
                    .by_name
                    .insert(
                        d,
                        Stanza {
                            logical: d,
                            method,
                            ..Stanza::default()
                        },
                    )
                    .is_some()
                {
                    return Err(invalid());
                }
                current = Some(d);
            }
            b"source" | b"source-directory" | b"mapping" => {
                return Err(io::Error::other("unsupported interfaces directive"));
            }
            _ => {
                let Some(d) = current else { continue };
                let s = config.by_name.get_mut(d).ok_or_else(invalid)?;
                if !matches!(
                    key,
                    b"pre-up" | b"up" | b"post-up" | b"down" | b"pre-down" | b"post-down"
                ) {
                    s.options.push((key, rest));
                }
                match key {
                    b"address" => s.address = Some(rest),
                    b"netmask" => {
                        s.mask = Some(if rest.contains(&b'.') {
                            ipv4(rest)?
                        } else {
                            let len: u32 = num(rest)?;
                            if len > 32 {
                                return Err(invalid());
                            }
                            Ip::from(u32::MAX.checked_shl(32 - len).unwrap_or(0))
                        })
                    }
                    b"gateway" => s.gateway = Some(ipv4(rest)?),
                    b"metric" => s.metric = Some(num(rest)?),
                    b"mtu" => s.mtu = Some(num(rest)?),
                    b"pre-up" | b"up" | b"post-up" | b"down" | b"pre-down" | b"post-down" => {
                        s.hooks.push((key, rest))
                    }
                    _ => (),
                }
            }
        }
    }
    if implicit {
        config.by_name.entry(b"lo").or_insert(Stanza {
            logical: b"lo",
            method: b"loopback",
            ..Stanza::default()
        });
        if !config.auto.contains(&&b"lo"[..]) {
            config.auto.insert(0, b"lo")
        }
    }
    Ok(config)
}
struct Plan<'a> {
    up: bool,
    verbose: bool,
    dry: bool,
    cmd: &'a str,
}
impl Plan<'_> {
    fn step(&self, result: Result<()>) -> Result<()> {
        match result {
            Err(e) if !self.up && e.raw_os_error().is_some() => {
                eprintln!("{}: {e}", self.cmd);
                Ok(())
            }
            other => other,
        }
    }
    fn trace(&self, s: &[u8]) -> Result<()> {
        if self.dry || self.verbose {
            let mut err = io::stderr().lock();
            err.write_all(s)?;
            writeln!(err)?
        }
        Ok(())
    }
    fn environment(&self, p: &mut Command, s: &Stanza, dev: &[u8], before: bool) {
        let phase = match (self.up, before) {
            (true, true) => "pre-up",
            (true, false) => "post-up",
            (false, true) => "pre-down",
            (false, false) => "post-down",
        };
        p.env("IFACE", OsStr::from_bytes(dev))
            .env("LOGICAL", OsStr::from_bytes(s.logical))
            .env("ADDRFAM", if dev == b"--all" { "meta" } else { "inet" })
            .env("METHOD", OsStr::from_bytes(s.method))
            .env("MODE", if self.up { "start" } else { "stop" })
            .env("PHASE", phase)
            .env("VERBOSITY", if self.verbose { "1" } else { "0" });
        for &(key, value) in &s.options {
            let mut var = b"IF_".to_vec();
            var.extend(key.iter().filter_map(|b| match b {
                b'-' | b'_' => Some(b'_'),
                b if b.is_ascii_alphanumeric() => Some(b.to_ascii_uppercase()),
                _ => None,
            }));
            p.env(OsStr::from_bytes(&var), OsStr::from_bytes(value));
        }
    }
    fn scripts(&self, n: &Net, before: bool, dev: &[u8], s: &Stanza) -> Result<()> {
        let phase = match (self.up, before) {
            (true, true) => "pre-up",
            (true, false) => "up",
            (false, true) => "down",
            (false, false) => "post-down",
        };
        let path = format!("/etc/network/if-{phase}.d");
        let opt = if self.up { " --exit-on-error" } else { "" };
        let trace = if self.verbose { " --verbose" } else { "" };
        self.trace(format!("run-parts{opt}{trace} {path}").as_bytes())?;
        if !self.dry && !n.fixture() && Path::new(&path).is_dir() {
            let mut p = Command::new("/usr/bin/run-parts");
            if self.up {
                p.arg("--exit-on-error");
            }
            if self.verbose {
                p.arg("--verbose");
            }
            self.environment(&mut p, s, dev, before);
            if !p.arg(path).status()?.success() && self.up {
                return Err(io::Error::other("interface scripts failed"));
            }
        }
        Ok(())
    }
    fn hooks(&self, n: &Net, s: &Stanza, dev: &[u8], before: bool) -> Result<()> {
        for &(key, body) in &s.hooks {
            let selected = match (self.up, before) {
                (true, true) => key == b"pre-up",
                (true, false) => matches!(key, b"up" | b"post-up"),
                (false, true) => matches!(key, b"down" | b"pre-down"),
                (false, false) => key == b"post-down",
            };
            if !selected {
                continue;
            }
            self.trace(body)?;
            if !self.dry && !n.fixture() {
                let mut p = Command::new("/bin/sh");
                self.environment(&mut p, s, dev, before);
                if !p.arg("-c").arg(OsStr::from_bytes(body)).status()?.success() && self.up {
                    return Err(io::Error::other("interface hook failed"));
                }
            }
        }
        Ok(())
    }
    fn apply(&self, n: &mut Net, dev: &[u8], logical: &[u8], s: &Stanza) -> Result<()> {
        let static_ip = match s.method {
            b"static" => {
                let a = s.address.ok_or_else(invalid)?;
                let c = prefix(a)?;
                let (IpAddr::V4(ip), IpAddr::V4(m)) = (c.address(), c.netmask()) else {
                    return Err(invalid());
                };
                let mask = s
                    .mask
                    .or_else(|| a.contains(&b'/').then_some(m))
                    .ok_or_else(invalid)?;
                let cidr = bu_inet::Cidr::from_netmask(ip, mask).ok_or_else(invalid)?;
                Some((ip, mask, cidr.prefix_len()))
            }
            b"manual" | b"loopback" | b"dhcp" => None,
            _ => return Err(io::Error::other("unsupported interface method")),
        };
        if self.up {
            self.trace(b"")?
        }
        if self.verbose {
            let mut line = format!(
                "{}: {} interface ",
                self.cmd,
                if self.up {
                    "configuring"
                } else {
                    "deconfiguring"
                }
            )
            .into_bytes();
            line.extend_from_slice(dev);
            line.push(b'=');
            line.extend_from_slice(logical);
            line.extend_from_slice(b" (inet)");
            self.trace(&line)?
        }
        if self.up {
            self.hooks(n, s, dev, true)?
        }
        self.step(self.scripts(n, true, dev, s))?;
        if !self.up {
            self.step(self.hooks(n, s, dev, true))?
        }
        let action = |a: &[u8], b: &[u8]| self.trace(&[a, dev, b].concat());
        if self.up {
            if let Some(m) = s.mtu {
                action(b"ip link set dev ", format!(" mtu {m}").as_bytes())?;
                if !self.dry {
                    n.mtu(dev, m)?
                }
            }
            if let Some((ip, mask, len)) = static_ip {
                action(format!("ip addr add {ip}/{len} dev ").as_bytes(), b"")?;
                if !self.dry {
                    n.set_address(dev, ip, Some(mask))?
                }
            }
            if s.method == b"manual" {
                self.trace(b"\n")?
            }
            action(
                b"ip link set dev ",
                if s.method == b"manual" {
                    b" up 2>/dev/null || true"
                } else {
                    b" up"
                },
            )?;
            if !self.dry {
                n.up(dev, true)?
            }
        }
        if s.method == b"dhcp" {
            action(
                if self.up {
                    b"dhcp renew "
                } else {
                    b"dhcp release "
                },
                b"",
            )?;
            if !self.dry {
                self.step(n.dhcp(dev, self.up))?
            }
        }
        if let Some(gw) = s.gateway {
            let verb = if self.up { "add" } else { "del" };
            let suffix = s.metric.map(|m| format!(" metric {m}")).unwrap_or_default();
            action(
                format!("ip route {verb} default via {gw} dev ").as_bytes(),
                suffix.as_bytes(),
            )?;
            if !self.dry {
                self.step(n.route(self.up, prefix(b"default")?, Some(gw), Some(dev), s.metric))?
            }
        }
        if !self.up {
            if s.method != b"loopback" {
                action(b"ip -4 addr flush dev ", b" 2>/dev/null || true")?;
                if !self.dry {
                    self.step(n.set_address(dev, Ip::UNSPECIFIED, None))?
                }
            }
            action(b"ip link set dev ", b" down 2>/dev/null || true")?;
            if !self.dry {
                self.step(n.up(dev, false))?
            }
        }
        self.step(self.hooks(n, s, dev, false))?;
        self.step(self.scripts(n, false, dev, s))?;
        if !self.up {
            self.trace(b"")?
        }
        Ok(())
    }
}
fn run(n: &mut Net, a: Args, up: bool, cmd: &str) -> Result<()> {
    let mut plan = Plan {
        up,
        cmd,
        dry: false,
        verbose: false,
    };
    let (mut all, mut force, mut implicit) = (false, false, true);
    let mut file = n.root.join("etc/network/interfaces");
    let mut dir = n.root.join("run/network");
    let mut wanted = vec![];
    let mut it = a.iter().copied();
    while let Some(arg) = it.next() {
        match arg {
            b"--force" => force = true,
            b"--no-loopback" => implicit = false,
            b"--no-act" => plan.dry = true,
            b"--verbose" => plan.verbose = true,
            b"--all" => all = true,
            b"-i" | b"--interfaces" => {
                file = PathBuf::from(OsStr::from_bytes(it.next().ok_or_else(invalid)?))
            }
            _ if arg.starts_with(b"--interfaces=") => {
                file = PathBuf::from(OsStr::from_bytes(&arg[13..]))
            }
            _ if arg.starts_with(b"--state-dir=") => {
                dir = PathBuf::from(OsStr::from_bytes(&arg[12..]))
            }
            [b'-', rest @ ..] => {
                for c in rest {
                    match c {
                        b'a' => all = true,
                        b'n' => plan.dry = true,
                        b'v' => plan.verbose = true,
                        _ => return Err(invalid()),
                    }
                }
            }
            _ => wanted.push(arg),
        }
    }
    if all != wanted.is_empty() {
        return Err(invalid());
    }
    let data = read(file)?;
    let config = parse(&data, implicit)?;
    let state_path = dir.join("ifstate");
    let _lock = if !plan.dry {
        fs::create_dir_all(&dir)?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".ifstate.lock"))?;
        bu_sys::lock_exclusive(lock.as_fd())?;
        Some(lock)
    } else {
        None
    };
    let state = optional(&state_path)?;
    let mut active = vec![];
    for l in lines(&state) {
        if active.len() >= 4096 {
            return Err(invalid());
        }
        let mut pair = l.splitn(2, |&b| b == b'=');
        let dev = name(pair.next().ok_or_else(invalid)?)?;
        active.push((dev, name(pair.next().unwrap_or(dev))?))
    }
    if all {
        if up {
            wanted = config.auto.clone()
        } else {
            wanted = active
                .iter()
                .filter(|(_, l)| config.by_name.contains_key(l))
                .map(|&(d, _)| d)
                .collect()
        }
        plan.scripts(
            n,
            true,
            b"--all",
            &Stanza {
                logical: b"--all",
                method: b"none",
                ..Stanza::default()
            },
        )?
    }
    let mut failed = false;
    for arg in wanted {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let dev = name(parts.next().ok_or_else(invalid)?)?;
        let previous = active.iter().find(|&&(d, _)| d == dev).map(|&(_, l)| l);
        let logical = name(
            parts
                .next()
                .or(if up { None } else { previous })
                .unwrap_or(dev),
        )?;

        // ifup(8) names an interface without a stanza before it reads state;
        // with -a it goes on to the next one and fails at the end.
        if (!all || up) && !config.by_name.contains_key(logical) {
            let text = [cmd.as_bytes(), b": unknown interface ", dev, b"\n"].concat();
            if !all {
                return Err(refuse(text, 1));
            }
            io::stderr().lock().write_all(&text)?;
            failed = true;
            continue;
        }
        let marker = dir.join(OsStr::from_bytes(&[b"ifstate.".as_slice(), dev].concat()));
        let configured = previous.is_some() && marker.is_file();
        if !force && configured == up {
            if !all {
                let mut err = io::stderr().lock();
                write!(err, "{cmd}: interface ")?;
                err.write_all(dev)?;
                writeln!(
                    err,
                    " {}",
                    if up {
                        "already configured"
                    } else {
                        "not configured"
                    }
                )?
            }
            continue;
        }
        let result = config
            .by_name
            .get(logical)
            .ok_or_else(|| io::Error::other("unknown interface"))
            .and_then(|s| plan.apply(n, dev, logical, s));
        if let Err(e) = result {
            if !all {
                return Err(e);
            }
            // The interface name's bytes pass through unchanged.
            let mut err = io::stderr().lock();
            write!(err, "{cmd}: ")?;
            err.write_all(dev)?;
            writeln!(err, ": {e}")?;
            failed = true;
            continue;
        }
        if !plan.dry {
            active.retain(|&(d, _)| d != dev);
            if up {
                active.push((dev, logical));
                fs::write(&marker, logical)?
            } else if marker.exists() {
                fs::remove_file(&marker)?
            }
            let mut content = vec![];
            for (d, l) in &active {
                content.extend_from_slice(d);
                content.push(b'=');
                content.extend_from_slice(l);
                content.push(10)
            }
            let path = dir.join(".ifstate.new");
            let mut tmp = fs::File::options()
                .create_new(true)
                .write(true)
                .open(&path)?;
            tmp.write_all(&content)?;
            fs::rename(path, &state_path)?;
        }
    }
    if all {
        plan.scripts(
            n,
            false,
            b"--all",
            &Stanza {
                logical: b"--all",
                method: b"none",
                ..Stanza::default()
            },
        )?
    }
    if failed {
        // Each failure has its own line; ifup(8) adds no summary.
        return Err(refuse(Vec::new(), 1));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn inline_hook_receives_stanza_and_phase() {
    let config=parse(b"iface office inet static\n address example-address\n dns-search example\n up test \"$IFACE/$LOGICAL/$ADDRFAM/$METHOD/$MODE/$PHASE/$VERBOSITY/$IF_ADDRESS/$IF_DNS_SEARCH\" = test0/office/inet/static/start/post-up/0/example-address/example\n",false).unwrap();
    let plan = Plan {
        up: true,
        dry: false,
        verbose: false,
        cmd: "ifup",
    };
    let n = Net::open().unwrap();
    assert!(!n.fixture());
    plan.hooks(&n, &config.by_name[b"office".as_slice()], b"test0", false)
        .unwrap();
}
