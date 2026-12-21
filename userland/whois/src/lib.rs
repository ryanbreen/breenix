//! RFC 3912 and the GNU Inetutils chapter on whois.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};

type Server = (Vec<u8>, u16);
fn referral(line: &[u8]) -> Option<Server> {
    let mut parts = line.trim_ascii().splitn(2, |b| *b == b':');
    match &parts.next()?.trim_ascii().to_ascii_lowercase()[..] {
        b"refer" | b"whois" | b"whois server" | b"registrar whois server" | b"referralserver" => {}
        _ => return None,
    }
    let value = parts.next()?.trim_ascii().to_ascii_lowercase();
    let addr = value.strip_prefix(b"whois://").unwrap_or(&value);
    let mut parts = addr
        .strip_suffix(b"/")
        .unwrap_or(addr)
        .splitn(2, |b| *b == b':');
    let host = parts.next()?;
    if host.is_empty()
        || !host
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(b))
    {
        return None;
    }
    let port = match parts.next() {
        None => 43,
        Some(raw) => std::str::from_utf8(raw)
            .ok()?
            .parse()
            .ok()
            .filter(|v| *v != 0)?,
    };
    Some((host.to_vec(), port))
}
fn query(
    server: &Server,
    request: &[u8],
    hide: bool,
    verbose: bool,
    out: &mut impl Write,
) -> io::Result<Option<Server>> {
    let (host, port) = server;
    if verbose {
        out.write_all(b"Connecting to ")?;
        out.write_all(host)?;
        writeln!(out, " on port {port}")?;
    }
    let addresses = bu_inet::endpoints(host, *port)?;
    let mut stream = bu_inet::try_addresses(&addresses, |a| {
        bu_inet::connect(a, Some(Duration::from_secs(30))).map_err(refused)
    })?;
    stream.write_all(request)?;
    let mut input = BufReader::new(stream).take(16 * 1024 * 1024);
    let mut next = None;
    let mut line = Vec::new();
    let mut disclaimer = false;
    loop {
        line.clear();
        if input.read_until(10, &mut line)? == 0 {
            break;
        }
        if line.ends_with(b"\r\n") {
            line.remove(line.len() - 2);
        }
        if next.is_none() {
            next = referral(&line)
        }
        if hide {
            let text = line.trim_ascii().to_ascii_lowercase();
            if text.is_empty() {
                disclaimer = false
            }
            if [
                b"terms of use:".as_slice(),
                b"notice:",
                b"disclaimer:",
                b"% terms of use",
                b">>> last update",
            ]
            .iter()
            .any(|s| text.starts_with(s))
            {
                disclaimer = true;
            }
            if disclaimer {
                continue;
            }
        }
        out.write_all(&line)?;
    }
    if input.limit() == 0 {
        return Err(io::Error::other("response too large"));
    }
    Ok(next)
}
fn initial_server(object: &[u8], configured: Option<OsString>) -> Vec<u8> {
    if bu_inet::parse_ip(object).is_none() && !object.starts_with(b"AS") {
        if let Some(name) = configured {
            return name.into_encoded_bytes();
        }
    }
    format!("whois.{}", "iana.org").into_bytes()
}
fn run(args: &[OsString]) -> io::Result<()> {
    let mut specs = vec![
        Spec::new("server", Some('h'), Required),
        Spec::new("port", Some('p'), Required),
        Spec::new("verbose", Some('V'), Flag),
        Spec::new("hide", Some('H'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", None, Flag),
    ];
    for name in [
        "a", "F", "g", "i", "l", "L", "m", "M", "q", "r", "R", "s", "S", "t", "T", "x",
    ] {
        let ch = name.as_bytes()[0];
        specs.push(Spec::new(
            name,
            Some(char::from(ch)),
            if b"giqstT".contains(&ch) {
                Required
            } else {
                Flag
            },
        ));
    }
    let parsed = bu_opt::getopt_native(&specs, args)
        .map_err(|_| io::Error::other("invalid option or missing argument"))?;
    let mut host = None;
    let mut port = 43;
    let mut hide = std::env::var_os("WHOIS_HIDE").is_some();
    let mut verbose = false;
    let mut follow = true;
    let mut words = Vec::new();
    let mut standalone = false;
    for opt in parsed.options {
        match opt.name {
            "version" => {
                println!(
                    "{}",
                    bu_diag::version_line("whois", env!("CARGO_PKG_VERSION"))
                );
                return Ok(());
            }
            "help" | "usage" => {
                println!("Usage: whois [-h SERVER] [-p PORT] [-HrRV] OBJECT ...\nAsk a registry over TCP. -H hides legal notices, -V shows connections,\n-r disables recursion, and -R requests the local object.\nRegistry switches: -a -F -g RANGE -i ATTR -l -L -m -M -q INFO -s SOURCE -S -t TYPE -T TYPES -x");
                return Ok(());
            }
            "server" => host = Some(opt.value.unwrap().as_bytes().to_vec()),
            "port" => port = bu_inet::service(opt.value.unwrap().as_bytes(), b"tcp")?,
            "verbose" => verbose = true,
            "hide" => hide = true,
            name => {
                follow &= !matches!(name, "r" | "R" | "F");
                standalone |= matches!(name, "q" | "t" | "g");
                words.push(format!("-{name}").into_bytes());
                if let Some(arg) = opt.value {
                    words.push(arg.as_bytes().to_vec())
                }
            }
        }
    }
    if !standalone && parsed.operands.is_empty() {
        return Err(io::Error::other("missing query"));
    }
    let object = parsed
        .operands
        .first()
        .map_or(b"".as_slice(), |s| s.as_bytes());
    let host = host.unwrap_or_else(|| initial_server(object, std::env::var_os("WHOIS_SERVER")));
    let mut out = io::stdout().lock();
    if !words.is_empty() && bu_inet::parse_ip(&host).is_some() {
        writeln!(out, "Warning: RIPE flags used with a traditional server.")?;
    }
    words.extend(parsed.operands.iter().map(|s| s.as_bytes().to_vec()));
    let mut request = words.join(&b' ');
    if request.iter().any(|b| matches!(b, 10 | 13)) {
        return Err(io::Error::other("invalid query"));
    }
    request.extend(b"\r\n");
    let mut server = (host.to_ascii_lowercase(), port);
    let mut seen = std::collections::HashSet::new();
    for _ in 0..8 {
        if !seen.insert(server.clone()) {
            return Ok(());
        }
        match query(&server, &request, hide, verbose, &mut out)? {
            Some(next) if follow => server = next,
            _ => return Ok(()),
        }
    }
    Err(io::Error::other("too many referrals"))
}
/// A refused connect to the server. The reference
/// reports it as `connect: Connection refused` with status 2.
#[derive(Debug)]
struct Refused(String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "connect: {}", self.0)
    }
}
impl std::error::Error for Refused {}
/// Name a refused connect as the reference does; other errors are unchanged.
fn refused(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => io::Error::new(e.kind(), Refused(bu_inet::reason(&e))),
        _ => e,
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.get_ref().is_some_and(|d| d.is::<Refused>()) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("whois: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn domains_start_at_the_referral_registry() {
        let query = b"example.org";
        assert_eq!(initial_server(query, None), initial_server(b"AS1", None));
        assert_eq!(initial_server(query, Some("override".into())), b"override");
    }
    #[test]
    fn referral_is_a_server_field() {
        assert_eq!(
            referral(b" ReferralServer: whois://next:43/\r"),
            Some((b"next".to_vec(), 43))
        );
        assert_eq!(referral(b"note: query another server"), None);
        assert_eq!(referral(b"whois: bad name"), None);
    }
    #[test]
    fn only_a_refused_connect_is_renamed() {
        let e = refused(io::ErrorKind::ConnectionRefused.into());
        assert!(e.get_ref().is_some_and(|d| d.is::<Refused>()));
        assert_eq!(e.to_string(), "connect: Connection refused");
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::NetworkUnreachable] {
            let e = refused(kind.into());
            assert!(e.get_ref().is_none(), "{kind:?} keeps its own error");
            assert_eq!(e.kind(), kind);
        }
    }
}
