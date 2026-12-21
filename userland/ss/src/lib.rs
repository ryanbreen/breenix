//! Internet socket inspection using proc_pid_net(5) and proc_pid_fd(5).
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    process::ExitCode,
};
const HELP: &str = "Usage: ss [-tulpnasH] [state STATE] [sport = :PORT]
Show established and active Internet sockets. Select TCP (-t), UDP (-u),
listeners (-l), or all states (-a). Show owners with -p and numbers with -n.
Use -s for a summary or -H to omit column headings.";
const STATES: [&str; 12] = [
    "UNKNOWN",
    "ESTAB",
    "SYN-SENT",
    "SYN-RECV",
    "FIN-WAIT-1",
    "FIN-WAIT-2",
    "TIME-WAIT",
    "UNCONN",
    "CLOSE-WAIT",
    "LAST-ACK",
    "LISTEN",
    "CLOSING",
];
fn error() -> io::Error {
    io::Error::other("invalid socket record or filter")
}
/// A diagnostic in the reference's words, printed as these bytes, and the
/// status ss exits with.
#[derive(Debug)]
struct Refusal(Vec<u8>, u8);
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0.trim_ascii_end().escape_ascii())
    }
}
impl std::error::Error for Refusal {}
/// The TCP states of ss(8)'s state filter, as bits of their proc_pid_net(5)
/// codes, and its groups of states.
fn states(name: &[u8]) -> io::Result<u16> {
    const ALL: u16 = 0xffe;
    let code = |label: &str| STATES.iter().position(|s| *s == label).unwrap();
    let bit = |label| 1u16 << code(label);
    Ok(match name {
        b"established" => bit("ESTAB"),
        b"syn-sent" => bit("SYN-SENT"),
        b"syn-recv" => bit("SYN-RECV"),
        b"fin-wait-1" => bit("FIN-WAIT-1"),
        b"fin-wait-2" => bit("FIN-WAIT-2"),
        b"time-wait" => bit("TIME-WAIT"),
        b"closed" => bit("UNCONN"),
        b"close-wait" => bit("CLOSE-WAIT"),
        b"last-ack" => bit("LAST-ACK"),
        b"listening" => bit("LISTEN"),
        b"closing" => bit("CLOSING"),
        b"all" => ALL,
        b"connected" => ALL & !bit("LISTEN") & !bit("UNCONN"),
        b"synchronized" => ALL & !bit("LISTEN") & !bit("UNCONN") & !bit("SYN-SENT"),
        b"bucket" => bit("SYN-RECV") | bit("TIME-WAIT"),
        b"big" => ALL & !bit("SYN-RECV") & !bit("TIME-WAIT"),
        _ => {
            // Earlier releases took the column labels; keep them.
            let label = std::str::from_utf8(name).unwrap_or_default();
            match STATES[1..].iter().position(|s| s.eq_ignore_ascii_case(label)) {
                Some(i) => 1 << (i + 1),
                None => {
                    let text = [b"ss: wrong state name: ", name, b"\n"].concat();
                    return Err(io::Error::other(Refusal(text, 255)));
                }
            }
        }
    })
}
/// A port in a filter: a number or a service name from services(5), with
/// or without the leading colon.
fn port(word: &OsString) -> io::Result<u16> {
    let word = word.as_encoded_bytes();
    let word = word.strip_prefix(b":").unwrap_or(word);
    if let Some(n) = std::str::from_utf8(word).ok().and_then(|s| s.parse().ok()) {
        return Ok(n);
    }
    let services = bu_inet::config("/etc/services").unwrap_or_default();
    for line in services.split(|&b| b == b'\n') {
        let mut f = bu_inet::fields(line);
        if let (Some(name), Some(spec)) = (f.next(), f.next()) {
            if name == word {
                if let Some(n) = spec
                    .split(|&b| b == b'/')
                    .next()
                    .and_then(|n| std::str::from_utf8(n).ok()?.parse().ok())
                {
                    return Ok(n);
                }
            }
        }
    }
    let text = [
        b"Error: \"",
        word,
        b"\" does not look like a port.\nCannot parse dst/src address.\n",
    ]
    .concat();
    Err(io::Error::other(Refusal(text, 1)))
}
fn address(text: &str) -> io::Result<(IpAddr, u16)> {
    let (ip, port) = text.split_once(':').ok_or_else(error)?;
    let port = u16::from_str_radix(port, 16).map_err(|_| error())?;
    if !ip.is_ascii() || !matches!(ip.len(), 8 | 32) {
        return Err(error());
    }
    let mut bytes = [0; 16];
    for i in 0..ip.len() / 8 {
        let word = u32::from_str_radix(&ip[8 * i..8 * i + 8], 16).map_err(|_| error())?;
        bytes[4 * i..4 * i + 4].copy_from_slice(&word.to_ne_bytes())
    }
    let addr = if ip.len() == 8 {
        IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
    } else {
        IpAddr::V6(Ipv6Addr::from(bytes))
    };
    Ok((addr, port))
}
fn owners() -> io::Result<HashMap<u64, Vec<u8>>> {
    let p = bu_proc::Proc::new("/");
    let mut map: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut seen = 0;
    for entry in fs::read_dir(p.procfs())?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(link) = fs::read_link(fd.path()) else {
                continue;
            };
            let Some(ino) = link
                .to_str()
                .and_then(|s| s.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok())
            else {
                continue;
            };
            let Ok(st) = p.stat(pid) else { continue };
            seen += 1;
            if seen > 65536 {
                return Err(io::Error::other("too many socket owners"));
            }
            let v = map.entry(ino).or_default();
            if !v.is_empty() {
                v.push(b',')
            }
            v.extend(b"(\"");
            v.extend(st.comm.iter().take(256));
            write!(
                v,
                "\",pid={pid},fd={})",
                fd.file_name().to_str().ok_or_else(error)?
            )?;
        }
    }
    Ok(map)
}
fn portname(ip: IpAddr, port: u16, proto: &str, services: &[u8]) -> String {
    let ip = if ip.is_ipv6() {
        format!("[{}]", bu_inet::presentation(ip))
    } else {
        ip.to_string()
    };
    if port == 0 {
        return format!("{ip}:*");
    }
    let key = format!("{port}/{proto}");
    for line in services.split(|b| *b == 10) {
        let mut f = bu_inet::fields(line);
        if let (Some(n), Some(v)) = (f.next(), f.next()) {
            if v == key.as_bytes() {
                if let Ok(n) = std::str::from_utf8(n) {
                    return format!("{ip}:{n}");
                }
            }
        }
    }
    format!("{ip}:{port}")
}
fn run(mut argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut flags = Vec::new();
    let mut state: Option<u16> = None;
    let mut sport = None;
    while let Some(arg) = argv.next() {
        match arg.as_encoded_bytes() {
            b"--help" => {
                println!("{HELP}");
                return Ok(());
            }
            b"-V" | b"--version" => {
                println!("{}", bu_diag::version_line("ss", env!("CARGO_PKG_VERSION")));
                return Ok(());
            }
            b"--summary" => flags.push(b's'),
            b"--all" => flags.push(b'a'),
            b"state" => {
                let s = argv.next().ok_or_else(error)?;
                *state.get_or_insert(0) |= states(s.as_encoded_bytes())?;
            }
            b"sport" => {
                if argv.next().as_deref() != Some("=".as_ref()) {
                    return Err(error());
                }
                sport = Some(port(&argv.next().ok_or_else(error)?)?);
            }
            [b'-', rest @ ..] if rest.iter().all(|b| b"tulpnasH46".contains(b)) => {
                flags.extend_from_slice(rest)
            }
            _ => return Err(error()),
        }
    }
    let has = |c| flags.contains(&c);
    // ss(8) drops the State column when the filter names one state.
    let column = state.is_none_or(|m: u16| m.count_ones() != 1);
    let summary = has(b's');
    let tcp = summary || has(b't') || !has(b'u');
    let udp = summary || has(b'u') || !has(b't');
    let processes = if has(b'p') { owners()? } else { HashMap::new() };
    let services = if has(b'n') || summary {
        vec![]
    } else {
        bu_inet::config("/etc/services").unwrap_or_default()
    };
    let mut out = io::stdout().lock();
    let mut count = [0usize; 4];
    let mut established = 0;
    let mut waiting = 0;
    if !summary && !has(b'H') {
        writeln!(
            out,
            "{}{}Recv-Q Send-Q Local Address:Port Peer Address:Port{}",
            if tcp && udp { "Netid " } else { "" },
            if column { "State  " } else { "" },
            if has(b'p') { " Process" } else { "" }
        )?
    }
    for (idx, table) in ["tcp", "tcp6", "udp", "udp6"].iter().enumerate() {
        let is_tcp = idx < 2;
        if (if is_tcp { !tcp } else { !udp }) || has(if idx % 2 == 1 { b'4' } else { b'6' }) {
            continue;
        }
        let file = match File::open(format!("/proc/net/{table}")) {
            Ok(f) => f,
            Err(e)
                if idx % 2 == 1
                    && matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let mut rows = BufReader::new(file);
        let mut line = String::new();
        let mut header = true;
        loop {
            line.clear();
            let n = rows.by_ref().take(8193).read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if n > 8192 {
                return Err(error());
            }
            if header {
                header = false;
                continue;
            }
            let mut f = line.split_ascii_whitespace().skip(1);
            let (local, lp) = address(f.next().ok_or_else(error)?)?;
            let (peer, rp) = address(f.next().ok_or_else(error)?)?;
            let code =
                usize::from_str_radix(f.next().ok_or_else(error)?, 16).map_err(|_| error())?;
            let label = STATES.get(code).ok_or_else(error)?;
            if is_tcp && code == 6 {
                waiting += 1;
            } else {
                count[idx] += 1;
            }
            established += usize::from(is_tcp && code == 1);
            let passive = code == if is_tcp { 10 } else { 7 };
            if summary
                || sport.is_some_and(|p| p != lp)
                || state.map_or(
                    !has(b'a') && (passive != has(b'l') || is_tcp && code == 6),
                    |s| s & (1 << code) == 0,
                )
            {
                continue;
            }
            let (tx, rx) = f
                .next()
                .unwrap_or("0:0")
                .split_once(':')
                .ok_or_else(error)?;
            let queue = |s| u64::from_str_radix(s, 16).map_err(|_| error());
            let proto = if is_tcp { "tcp" } else { "udp" };
            if tcp && udp {
                write!(out, "{proto:<6}")?
            }
            if column {
                write!(out, "{label:<6} ")?;
            }
            write!(
                out,
                "{:<6} {:<6} {} {}",
                queue(rx)?,
                queue(tx)?,
                portname(local, lp, proto, &services),
                portname(peer, rp, proto, &services)
            )?;
            if let Some(v) = f
                .nth(4)
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|i| processes.get(&i))
            {
                out.write_all(b" users:(")?;
                out.write_all(v)?;
                out.write_all(b")")?
            }
            writeln!(out)?;
        }
    }
    if summary {
        let v4 = bu_inet::config("/proc/net/sockstat").unwrap_or_default();
        let v6 = bu_inet::config("/proc/net/sockstat6").unwrap_or_default();
        let stat = |data: &[u8], row: &str, key: &str| -> Option<usize> {
            let mut fields = std::str::from_utf8(data)
                .ok()?
                .lines()
                .find(|l| l.starts_with(row))?
                .split_ascii_whitespace();
            fields.find(|&v| v == key)?;
            fields.next()?.parse().ok()
        };
        let tcp4 = stat(&v4, "TCP:", "inuse").unwrap_or(count[0]);
        let tcp6 = stat(&v6, "TCP6:", "inuse").unwrap_or(count[1]);
        let udp4 = stat(&v4, "UDP:", "inuse").unwrap_or(count[2]);
        let udp6 = stat(&v6, "UDP6:", "inuse").unwrap_or(count[3]);
        let raw4 = stat(&v4, "RAW:", "inuse").unwrap_or_default();
        let raw6 = stat(&v6, "RAW6:", "inuse").unwrap_or_default();
        let inet4 = tcp4 + udp4 + raw4;
        let inet6 = tcp6 + udp6 + raw6;
        let total = stat(&v4, "sockets:", "used").unwrap_or(inet4 + inet6);
        let waiting = stat(&v4, "TCP:", "tw").unwrap_or(waiting);
        let orphan = stat(&v4, "TCP:", "orphan").unwrap_or_default();
        let allocated = stat(&v4, "TCP:", "alloc").unwrap_or(tcp4 + tcp6) + waiting;
        let closed = allocated.saturating_sub(tcp4 + tcp6);
        writeln!(out,"Total: {total}\nTCP:   {allocated} (estab {established}, closed {closed}, orphaned {orphan}, timewait {waiting})\n\nTransport Total     IP        IPv6")?;
        for (label, ip, ip6) in [
            ("RAW", raw4, raw6),
            ("UDP", udp4, udp6),
            ("TCP", tcp4, tcp6),
            ("INET", inet4, inet6),
            (
                "FRAG",
                stat(&v4, "FRAG:", "inuse").unwrap_or_default(),
                stat(&v6, "FRAG6:", "inuse").unwrap_or_default(),
            ),
        ] {
            writeln!(out, "{label}\t  {:<10}{ip:<10}{ip6}", ip + ip6)?;
        }
    }
    Ok(())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv.skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(Refusal(text, status)) = e.get_ref().and_then(|x| x.downcast_ref()) {
                let _ = io::stderr().lock().write_all(text);
                return ExitCode::from(*status);
            }
            eprintln!("ss: {e}");
            ExitCode::FAILURE
        }
    }
}
