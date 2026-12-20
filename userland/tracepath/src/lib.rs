use bu_inet::echo::{destination, Probe};
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
use std::{
    net::SocketAddrV4,
    time::{Duration, Instant},
};
const NAME: &str = "tracepath";
const HELP:&str="Usage: tracepath [-4nb] [-l BYTES] [-m HOPS] [-p PORT] DESTINATION\nTrace IPv4 UDP hops. -n prints addresses, and -b adds addresses to names.\nIPv6, ICMP extensions, and PMTU reporting are unavailable.";
const OPTIONS: &[Spec] = &[
    Spec::new("4", Some('4'), Arg::Flag),
    Spec::new("6", Some('6'), Arg::Flag),
    Spec::new("n", Some('n'), Arg::Flag),
    Spec::new("b", Some('b'), Arg::Flag),
    Spec::new("l", Some('l'), Arg::Required),
    Spec::new("m", Some('m'), Arg::Required),
    Spec::new("p", Some('p'), Arg::Required),
    Spec::new("e", Some('e'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = write!(err, "{NAME}: ");
            let _ = err.write_all(e.as_encoded_bytes());
            let _ = writeln!(err);
            return ExitCode::FAILURE;
        }
    };
    for o in &p.options {
        match o.name {
            "help" | "usage" => return bu_sys::finish(NAME, writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    NAME,
                    writeln!(
                        io::stdout(),
                        "{NAME} (Breenix Wonderland) {}",
                        env!("CARGO_PKG_VERSION")
                    ),
                )
            }
            _ => (),
        }
    }
    match run(p) {
        Ok(n) => ExitCode::from(n),
        Err(e) => bu_sys::finish(NAME, Err(e)),
    }
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };

    let number = |key, default, max: i64| -> io::Result<Option<u32>> {
        let Some(s) = value(key) else {
            return Ok(Some(default));
        };
        let v = s.to_str().and_then(|s| s.parse::<i64>().ok());
        if let Some(v) = v.filter(|v| (0..=max).contains(v)) {
            return Ok(Some(v as u32));
        }
        let mut err = io::stderr().lock();
        write!(err, "tracepath: invalid argument: '")?;
        err.write_all(s.as_encoded_bytes())?;
        writeln!(err, "': out of range: 0 <= value <= {max}")?;
        Ok(None)
    };
    let Some(size) = number("l", 60, i32::MAX.into())? else {
        return Ok(1);
    };
    let Some(max) = number("m", 30, 255)? else {
        return Ok(1);
    };
    let Some(port) = number("p", 44444, 65535)? else {
        return Ok(1);
    };
    if has("6") || has("e") {
        return Err(io::Error::other("IPv6 and ICMP extensions unavailable"));
    }
    if !(30..=65535).contains(&size) || port == 0 {
        return Err(io::Error::other("invalid packet length or port"));
    }
    let [dest] = p.operands.as_slice() else {
        return Err(io::Error::other("expected one destination"));
    };
    let ip = destination(dest)?;
    let mut out = io::stdout().lock();
    for hop in 1..=max {
        let addr = SocketAddrV4::new(ip, ((port + hop - 2) % 65535 + 1) as u16);
        let mut probe = Probe::new(addr, (size - 28) as usize)?;
        let sent = probe.send(hop as u16, Some(hop as u8))?;
        let answer = probe.receive(Instant::now() + Duration::from_secs(1))?;
        write!(out, "{hop:2}:  ")?;
        let Some(a) = answer else {
            writeln!(out, "no reply")?;
            continue;
        };
        let ms = sent.elapsed(a.time).as_secs_f64() * 1000.;
        if let Some(name) = (!has("n") || has("b"))
            .then(|| ptr(a.from.into()))
            .flatten()
        {
            out.write_all(&name)?;
            if has("b") {
                write!(out, " ({})", a.from)?
            }
        } else {
            write!(out, "{}", a.from)?
        }
        write!(out, "  {ms:.3}ms")?;
        match a.error {
            Some((3, 3)) if a.from == ip => {
                writeln!(out, " reached\n     Resume: hops {hop}")?;
                return Ok(0);
            }
            Some((11, 0)) => writeln!(out)?,
            Some((3, code)) => {
                writeln!(
                    out,
                    " {}",
                    match code {
                        0 => "!N",
                        1 => "!H",
                        4 => "!F",
                        13 => "!A",
                        _ => "!P",
                    }
                )?;
                return Ok(1);
            }
            _ => writeln!(out, " !")?,
        }
    }
    writeln!(out, "     Too many hops: {max}")?;
    Ok(0)
}
fn ptr(ip: std::net::IpAddr) -> Option<Vec<u8>> {
    let resolver = bu_dns::Resolver::load(53);
    let client = bu_dns::Client {
        server: *resolver.servers.first()?,
        timeout: Duration::from_secs(1),
        tcp: false,
        edns: false,
    };
    client
        .ask(&bu_dns::reverse(ip), 12, true)
        .ok()?
        .records
        .into_iter()
        .find(|r| r.ty == 12 && r.section == 0)
        .map(|r| r.data)
}
