//! BIND-style presentation and query selection.
use super::*;
use std::{ffi::OsString, process::ExitCode};
#[derive(PartialEq, Clone, Copy)]
pub enum Tool {
    Dig,
    Host,
    Nslookup,
}
use Tool::*;
fn usage(tool: Tool) -> &'static str {
    match tool{
 Dig=>"Usage: dig [@SERVER] [NAME] [TYPE] [-x ADDRESS] [-p PORT] [+short] [+trace] [+tcp]\nAsk for a record, follow referrals with +trace, or print just the data with +short.",
 Host=>"Usage: host [-t TYPE] [-p PORT] [-T] [-v] NAME [SERVER]\nLook up addresses and mail routing. A numeric NAME selects a reverse query.",
 Nslookup=>"Usage: nslookup [-type=TYPE] [-port=PORT] NAME [SERVER]\nQuery the selected resolver for a record or the name belonging to an address."
 }
}
/// A complete diagnostic with its exit status, kept as bytes so names
/// that are not UTF-8 reach stderr unchanged.
#[derive(Debug)]
struct Diagnostic {
    text: Vec<u8>,
    status: u8,
}
impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.text))
    }
}
impl std::error::Error for Diagnostic {}
fn name(tool: Tool) -> &'static str {
    match tool {
        Dig => "dig",
        Host => "host",
        Nslookup => "nslookup",
    }
}
fn diagnostic(tool: Tool, parts: &[&[u8]], status: u8) -> io::Error {
    let mut text = [name(tool).as_bytes(), b": "].concat();
    parts.iter().for_each(|p| text.extend_from_slice(p));
    io::Error::other(Diagnostic { text, status })
}
/// Resolve a server named on the command line. The root name has no address.
fn server(tool: Tool, s: &[u8], port: u16) -> Result<Vec<SocketAddr>> {
    match bare(s) {
        [] => Err(io::ErrorKind::NotFound.into()),
        _ => bu_inet::endpoints(s, port),
    }
    .map_err(|_| {
        diagnostic(
            tool,
            &[b"couldn't get address for '", s, b"': failure\n"],
            1,
        )
    })
}
/// The name +trace resolves for a glue-less NS target. A target is an
/// absolute name and stays one; only a numeric address written with the
/// root's trailing dot loses the dot, so that it parses as an address.
fn ns_target(data: &[u8]) -> &[u8] {
    match bare(data) {
        b if bu_inet::parse_ip(b).is_some() => b,
        _ => data,
    }
}
struct Options {
    tool: Tool,
    name: Vec<u8>,
    server: Option<Vec<u8>>,
    port: u16,
    ty: Option<u16>,
    short: bool,
    trace: bool,
    verbose: bool,
    rd: bool,
    tcp: bool,
    timeout: Duration,
    edns: bool,
    search: bool,
}
fn number(b: &[u8]) -> Result<u16> {
    std::str::from_utf8(b)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&x| x != 0)
        .ok_or_else(malformed)
}
fn owner(name: &[u8]) -> &[u8] {
    if name == b"." {
        name
    } else {
        bare(name)
    }
}
fn rcode(flags: u16) -> &'static str {
    match flags & 15 {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        _ => "UNKNOWN",
    }
}
/// nslookup's words before a record's data.
fn nslookup_label(out: &mut impl Write, rr: &Record) -> Result<()> {
    if matches!(rr.ty, 1 | 28) {
        out.write_all(b"Name:\t")?;
        out.write_all(owner(&rr.name))?;
        return out.write_all(b"\nAddress: ");
    }
    out.write_all(owner(&rr.name))?;
    write!(
        out,
        "\t{} = ",
        match rr.ty {
            15 => "mail exchanger",
            12 => "name",
            2 => "nameserver",
            5 => "canonical name",
            16 => "text",
            _ => "record",
        }
    )
}
/// nslookup's report on the replies to each queried type, in order. The
/// first reply decides "Non-authoritative answer:", and a later reply adds
/// only records of its own type, so an alias prints once. A name with no
/// answer to any type says so, and the report ends with a blank line.
/// Returns false when a reply carries an error status.
fn nslookup_report(out: &mut impl Write, name: &[u8], replies: &[(u16, Message)]) -> Result<bool> {
    let mut answered = false;
    for (i, (ty, m)) in replies.iter().enumerate() {
        if m.flags & 15 != 0 {
            out.write_all(b"** server can't find ")?;
            out.write_all(owner(name))?;
            writeln!(out, ": {}\n", rcode(m.flags))?;
            return Ok(false);
        }
        if i == 0 && m.flags & 0x400 == 0 {
            writeln!(out, "Non-authoritative answer:")?
        }
        for rr in m
            .records
            .iter()
            .filter(|r| r.section == 0 && r.ty != 41 && (i == 0 || r.ty == *ty))
        {
            answered = true;
            nslookup_label(out, rr)?;
            out.write_all(&rr.data)?;
            out.write_all(b"\n")?;
        }
    }
    if !answered {
        out.write_all(b"*** Can't find ")?;
        out.write_all(owner(name))?;
        out.write_all(b": No answer\n")?;
    }
    writeln!(out)?;
    Ok(true)
}
impl Options {
    fn parse(tool: Tool, mut args: impl Iterator<Item = OsString>) -> Result<Self> {
        let mut o = Self {
            tool,
            name: vec![],
            server: None,
            port: 53,
            ty: None,
            short: false,
            trace: false,
            verbose: false,
            rd: true,
            tcp: false,
            timeout: Duration::from_secs(5),
            edns: tool == Dig,
            search: tool != Dig,
        };
        let bad = || io::Error::other(usage(tool));
        while let Some(s) = args.next() {
            let b = s.as_encoded_bytes();
            // host has no +keywords: a leading plus starts an operand.
            if tool == Host && b.first() == Some(&b'+') {
                if o.name.is_empty() {
                    o.name = b.to_vec()
                } else if o.server.is_none() {
                    o.server = Some(b.to_vec())
                } else {
                    return Err(bad());
                }
                continue;
            }
            let mut value = || {
                args.next()
                    .map(OsString::into_encoded_bytes)
                    .ok_or_else(bad)
            };
            match b {
                b"+short" => o.short = true,
                b"+trace" => o.trace = true,
                b"+tcp" | b"-T" | b"-vc" => o.tcp = true,
                b"+norecurse" | b"-r" | b"-norecurse" => o.rd = false,
                b"+noedns" => o.edns = false,
                b"+search" => o.search = true,
                b"+nosearch" | b"-nosearch" => o.search = false,
                b"-v" if tool == Host => o.verbose = true,
                b"-t" if tool == Host => {
                    let t = value()?;
                    let ty = kind(&t)
                        .ok_or_else(|| diagnostic(tool, &[b"invalid type: ", &t, b"\n\n"], 2))?;
                    o.ty = Some(ty)
                }
                b"-t" => o.ty = Some(kind(&value()?).ok_or_else(bad)?),
                b"-x" => {
                    o.ty = Some(12);
                    o.name = reverse(bu_inet::parse_ip(&value()?).ok_or_else(bad)?)
                }
                b"-p" => o.port = number(&value()?)?,
                b"-W" => o.timeout = Duration::from_secs(number(&value()?)?.into()),
                [b'@', server @ ..] => o.server = Some(server.to_vec()),
                _ if b.starts_with(b"-type=") || b.starts_with(b"-querytype=") => {
                    o.ty = Some(kind(b.rsplit(|c| *c == b'=').next().unwrap()).ok_or_else(bad)?)
                }
                _ if b.starts_with(b"-port=") => o.port = number(&b[6..])?,
                _ if b.starts_with(b"+timeout=") || b.starts_with(b"-timeout=") => {
                    o.timeout = Duration::from_secs(number(&b[9..])?.into())
                }
                [b'-' | b'+', ..] | [] => return Err(bad()),
                _ if matches!(tool, Dig | Host)
                    && kind(b).is_some()
                    && (tool == Dig || !o.name.is_empty()) =>
                {
                    o.ty = kind(b)
                }
                _ if o.name.is_empty() => o.name = b.to_vec(),
                _ if tool != Dig && o.server.is_none() => o.server = Some(b.to_vec()),
                _ => return Err(bad()),
            }
        }
        if o.name.is_empty() {
            if tool != Dig {
                return Err(bad());
            }
            o.name.push(b'.');
            o.ty.get_or_insert(2);
        }
        if tool != Dig && o.ty.is_none() {
            if let Some(ip) = bu_inet::parse_ip(&o.name) {
                o.ty = Some(12);
                o.name = reverse(ip)
            }
        }
        Ok(o)
    }
    fn print(
        &self,
        out: &mut impl Write,
        name: &[u8],
        ty: u16,
        m: &Message,
        server: SocketAddr,
    ) -> Result<()> {
        let status = rcode(m.flags);
        if m.flags & 15 != 0 && self.tool != Dig {
            if self.tool == Host {
                out.write_all(b"Host ")?;
                out.write_all(owner(name))?;
                writeln!(out, " not found: {}({status})", m.flags & 15)?
            } else {
                out.write_all(b"** server can't find ")?;
                out.write_all(owner(name))?;
                writeln!(out, ": {status}")?
            }
            return Ok(());
        }
        if self.tool == Nslookup && !m.records.iter().any(|r| r.section == 0) {
            return Ok(());
        }
        let long = self.tool == Dig || self.verbose;
        if !self.short && long && !self.trace {
            writeln!(
                out,
                "\n;; ->>HEADER<<- opcode: QUERY, status: {status}, id: {}",
                m.id
            )?;
            write!(out, ";; flags:")?;
            for (mask, flag) in [
                (0x8000, "qr"),
                (0x400, "aa"),
                (0x200, "tc"),
                (0x100, "rd"),
                (0x80, "ra"),
                (0x20, "ad"),
                (0x10, "cd"),
            ] {
                if m.flags & mask != 0 {
                    write!(out, " {flag}")?;
                }
            }
            let [answer, authority, additional] = m.counts;
            writeln!(out,"; QUERY: 1, ANSWER: {answer}, AUTHORITY: {authority}, ADDITIONAL: {additional}\n\n;; QUESTION SECTION:")?;
            out.write_all(b";")?;
            out.write_all(bare(name))?;
            writeln!(out, ".\t\tIN\t{}", typename(ty))?;
        }
        if !self.short && self.tool == Nslookup && m.flags & 0x400 == 0 {
            writeln!(out, "Non-authoritative answer:")?
        }
        let mut section = None;
        for rr in &m.records {
            if rr.ty == 41
                || rr.section != 0 && (!long || self.short)
                || self.trace && rr.section == 2
            {
                continue;
            }
            if !self.short {
                if long {
                    if !self.trace && section != Some(rr.section) {
                        section = Some(rr.section);
                        writeln!(
                            out,
                            "\n;; {} SECTION:",
                            ["ANSWER", "AUTHORITY", "ADDITIONAL"][rr.section as usize]
                        )?
                    }
                    out.write_all(&rr.name)?;
                    write!(out, "\t\t{}\tIN\t{}\t", rr.ttl, typename(rr.ty))?;
                } else if self.tool == Host {
                    out.write_all(owner(&rr.name))?;
                    write!(
                        out,
                        " {} ",
                        match rr.ty {
                            1 => "has address",
                            28 => "has IPv6 address",
                            15 => "mail is handled by",
                            12 => "domain name pointer",
                            5 => "is an alias for",
                            2 => "name server",
                            16 => "descriptive text",
                            33 => "has SRV record",
                            _ => "has record",
                        }
                    )?;
                } else {
                    nslookup_label(out, rr)?
                }
            }
            if self.trace && self.short {
                write!(out, "{} ", typename(rr.ty))?;
            }
            out.write_all(&rr.data)?;
            if self.trace && self.short {
                write!(
                    out,
                    " from server {} in {} ms.",
                    server.ip(),
                    m.elapsed.as_millis()
                )?;
            }
            out.write_all(b"\n")?;
        }
        if !self.short {
            if self.trace {
                writeln!(
                    out,
                    ";; Received {} bytes from {}#{}",
                    m.size,
                    server.ip(),
                    server.port()
                )?
            } else if long {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(io::Error::other)?;
                let instant = bu_time::Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
                    .map_err(|_| io::Error::other("invalid time"))?;
                let when = bu_time::Zone::utc()
                    .format(instant, "%a %b %d %T UTC %Y")
                    .map_err(|_| io::Error::other("invalid time"))?;
                writeln!(
                    out,
                    "\n;; Query time: {} msec\n;; SERVER: {}#{}\n;; WHEN: {when}\n;; MSG SIZE  rcvd: {}",m.elapsed.as_millis(),
                    server.ip(),
                    server.port(),
                    m.size
                )?
            } else if self.tool == Nslookup {
                writeln!(out)?
            }
        }

        Ok(())
    }
    fn run(&self) -> Result<ExitCode> {
        let config = if self.server.is_none() || self.search && !self.name.contains(&b'.') {
            Resolver::load(self.port)
        } else {
            Resolver::default()
        };
        let mut servers = match &self.server {
            Some(s) => server(self.tool, s, self.port)?,
            None if config.servers.is_empty() => vec![SocketAddr::new(
                std::net::Ipv4Addr::LOCALHOST.into(),
                self.port,
            )],
            None => config.servers,
        };
        let server = servers[0];
        let mut c = Client {
            server,
            tcp: self.tcp,
            timeout: self.timeout,
            edns: self.edns,
        };
        let mut out = io::stdout().lock();
        if !self.short {
            if self.tool == Host && self.server.is_some() {
                writeln!(
                    out,
                    "Using domain server:\nName: {}\nAddress: {}#{}\nAliases: \n",
                    server.ip(),
                    server.ip(),
                    server.port()
                )?
            }
            if self.tool == Nslookup {
                writeln!(
                    out,
                    "Server:\t\t{}\nAddress:\t{}#{}\n",
                    server.ip(),
                    server.ip(),
                    server.port()
                )?
            }
        }
        let mut name = self.name.clone();
        let types: &[u16] = match &self.ty {
            Some(n) => std::slice::from_ref(n),
            None => match self.tool {
                Dig => &[1],
                Host => &[1, 28, 15],
                Nslookup => &[1, 28],
            },
        };
        if self.trace {
            let mut qname = &b"."[..];
            let mut ty = 2;
            for level in 0..32 {
                let m = c.ask_servers(&servers, qname, ty, level == 0)?;
                self.print(&mut out, qname, ty, &m, c.server)?;
                if level != 0
                    && (m.flags & 0x400 != 0
                        || m.records.iter().any(|r| r.section == 0)
                        || m.flags & 15 != 0)
                {
                    return Ok(ExitCode::SUCCESS);
                }
                servers.clear();
                for rr in m
                    .records
                    .iter()
                    .filter(|r| r.ty == 2 && r.section != 2)
                    .take(16)
                {
                    let before = servers.len();
                    for ip in m
                        .records
                        .iter()
                        .filter(|a| {
                            a.section == 2
                                && matches!(a.ty, 1 | 28)
                                && a.name.eq_ignore_ascii_case(&rr.data)
                        })
                        .filter_map(|a| bu_inet::parse_ip(&a.data))
                        .take(16)
                    {
                        servers.push(SocketAddr::new(ip, self.port));
                    }
                    if servers.len() == before {
                        if let Ok(addrs) = bu_inet::endpoints(ns_target(&rr.data), self.port) {
                            servers.extend(addrs.into_iter().take(16));
                        }
                    }
                }
                qname = &name;
                ty = types[0];
            }
            return Err(io::Error::other("too many referrals"));
        }
        // nslookup reports once all of its queries are answered.
        let collect = self.tool == Nslookup && !self.short && !self.verbose;
        let mut replies = Vec::new();
        for (i, &ty) in types.iter().enumerate() {
            let mut response = None;
            if i == 0 && self.search && !name.contains(&b'.') {
                for suffix in &config.search {
                    let candidate = [&name[..], b".", suffix].concat();
                    let m = c.ask_servers(&servers, &candidate, ty, self.rd)?;
                    if m.flags & 15 != 3 {
                        name = candidate;
                        response = Some(m);
                        break;
                    }
                }
            }
            let message = match response {
                Some(m) => m,
                None => c.ask_servers(&servers, &name, ty, self.rd)?,
            };
            if collect {
                let failed = message.flags & 15 != 0;
                replies.push((ty, message));
                if failed {
                    break;
                }
                continue;
            }
            self.print(&mut out, &name, ty, &message, c.server)?;
            if message.flags & 15 != 0 && self.tool != Dig {
                return Ok(ExitCode::FAILURE);
            }
        }
        if collect && !nslookup_report(&mut out, &name, &replies)? {
            return Ok(ExitCode::FAILURE);
        }
        Ok(ExitCode::SUCCESS)
    }
}
pub fn lookup(tool: Tool, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = argv.skip(1).peekable();
    if args.peek().is_some_and(|a| a == "--version") {
        let name = match tool {
            Dig => "dig",
            Host => "host",
            Nslookup => "nslookup",
        };
        let result = writeln!(io::stdout(), "{}", bu_diag::version_line(name, version));
        return ExitCode::from(u8::from(result.is_err()));
    }
    if args.peek().is_some_and(|a| a == "--help") {
        println!("{}", usage(tool));
        return ExitCode::SUCCESS;
    }
    match Options::parse(tool, args).and_then(|o| o.run()) {
        Ok(code) => code,
        Err(e) => {
            if let Some(d) = e.get_ref().and_then(|d| d.downcast_ref::<Diagnostic>()) {
                let _ = io::stderr().write_all(&d.text);
                return ExitCode::from(d.status);
            }
            eprintln!("{e}");
            if tool == Dig && e.kind() == io::ErrorKind::TimedOut {
                ExitCode::from(9)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{ns_target, nslookup_report, Message, Record};

    fn reply(flags: u16, records: &[(u16, &[u8], &[u8])]) -> Message {
        Message {
            id: 1,
            counts: [records.len() as u16, 0, 0],
            elapsed: std::time::Duration::ZERO,
            flags,
            records: records
                .iter()
                .map(|&(ty, name, data)| Record {
                    name: name.to_vec(),
                    ty,
                    ttl: 300,
                    data: data.to_vec(),
                    section: 0,
                })
                .collect(),
            size: 0,
        }
    }
    fn report(name: &[u8], replies: &[(u16, Message)]) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let ok = nslookup_report(&mut out, name, replies).unwrap();
        (out, ok)
    }

    // The reference ends each report with one blank line (#4352), whether
    // the server answered NXDOMAIN, nothing, or records.
    #[test]
    fn nslookup_reports_end_with_a_blank_line() {
        let (out, ok) = report(b"missing.test.", &[(15, reply(0x8483, &[]))]);
        assert_eq!(out, b"** server can't find missing.test: NXDOMAIN\n\n");
        assert!(!ok);
        let (out, ok) = report(b"web.test.", &[(15, reply(0x8480, &[]))]);
        assert_eq!(out, b"*** Can't find web.test: No answer\n\n");
        assert!(ok);
        let (out, _) = report(
            b"bare.test.",
            &[(1, reply(0x8180, &[])), (28, reply(0x8180, &[]))],
        );
        assert_eq!(
            out,
            b"Non-authoritative answer:\n*** Can't find bare.test: No answer\n\n"
        );
    }

    // With the default A and AAAA queries, an alias shows once and each
    // later query adds only its own type.
    #[test]
    fn nslookup_prints_an_alias_once_across_types() {
        let cname: (u16, &[u8], &[u8]) = (5, b"www.test.", b"web.test.");
        let a: (u16, &[u8], &[u8]) = (1, b"web.test.", b"192.0.2.1");
        let aaaa: (u16, &[u8], &[u8]) = (28, b"web.test.", b"2001:db8::1");
        let (out, ok) = report(
            b"www.test.",
            &[
                (1, reply(0x8480, &[cname, a])),
                (28, reply(0x8480, &[cname, aaaa])),
            ],
        );
        assert!(ok);
        assert_eq!(
            out,
            &b"www.test\tcanonical name = web.test.\nName:\tweb.test\nAddress: 192.0.2.1\n\
               Name:\tweb.test\nAddress: 2001:db8::1\n\n"[..]
        );
    }

    // Name bytes that are not UTF-8 reach the report unchanged.
    #[test]
    fn nslookup_keeps_name_bytes() {
        let (out, _) = report(b"\xff.test.", &[(1, reply(0x8483, &[]))]);
        assert_eq!(out, b"** server can't find \xff.test: NXDOMAIN\n\n");
    }

    #[test]
    fn ns_targets_stay_absolute_unless_numeric() {
        assert_eq!(ns_target(b"ns1.example."), b"ns1.example.");
        assert_eq!(ns_target(b"a.root-servers.net."), b"a.root-servers.net.");
        assert_eq!(ns_target(b"\xffns."), b"\xffns.");
        assert_eq!(ns_target(b"127.0.0.1."), b"127.0.0.1");
        assert_eq!(ns_target(b"::1."), b"::1");
    }
}
