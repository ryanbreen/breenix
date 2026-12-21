//! sshd(8)'s command line and the sshd_config(5) keywords this server
//! supports. Diagnostics follow the reference's wording where a case pins
//! it; keywords and values are bytes and stay bytes.
use crate::{log, report, Exit};
use std::{
    ffi::OsString,
    fs, io,
    net::Ipv4Addr,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub const DEFAULT_CONFIG: &str = "/etc/ssh/sshd_config";
#[cfg(any(target_os = "breenix", test))]
pub const DEFAULT_PORT: u16 = 22;

const USAGE: &[u8] = b"usage: sshd [-DetV] [-f config_file] [-h host_key_file] [-p port]";

/// OpenSSH's sshd(8) options that this server does not implement.
const UNSUPPORTED_FLAGS: &[u8] = b"46dGiqrT";
const UNSUPPORTED_VALUES: &[u8] = b"CcEgkou";

/// The sshd_config(5) keywords this server does not implement. A file that
/// uses one is refused rather than served with the setting ignored.
const UNSUPPORTED_KEYWORDS: &[&str] = &[
    "acceptenv",
    "addressfamily",
    "allowagentforwarding",
    "allowgroups",
    "allowstreamlocalforwarding",
    "allowtcpforwarding",
    "allowusers",
    "authenticationmethods",
    "authorizedkeyscommand",
    "authorizedkeyscommanduser",
    "authorizedkeysfile",
    "authorizedprincipalscommand",
    "authorizedprincipalscommanduser",
    "authorizedprincipalsfile",
    "banner",
    "casignaturealgorithms",
    "channeltimeout",
    "chrootdirectory",
    "ciphers",
    "clientalivecountmax",
    "clientaliveinterval",
    "compression",
    "denygroups",
    "denyusers",
    "disableforwarding",
    "exposeauthinfo",
    "fingerprinthash",
    "forcecommand",
    "gatewayports",
    "gssapiauthentication",
    "gssapicleanupcredentials",
    "gssapistrictacceptorcheck",
    "hostbasedacceptedalgorithms",
    "hostbasedauthentication",
    "hostbasedusesnamefrompacketonly",
    "hostcertificate",
    "hostkeyagent",
    "hostkeyalgorithms",
    "ignorerhosts",
    "ignoreuserknownhosts",
    "include",
    "ipqos",
    "kerberosauthentication",
    "kerberosgetafstoken",
    "kerberosorlocalpasswd",
    "kerberosticketcleanup",
    "kexalgorithms",
    "logingracetime",
    "loglevel",
    "logverbose",
    "macs",
    "match",
    "maxauthtries",
    "maxsessions",
    "maxstartups",
    "modulifile",
    "permitemptypasswords",
    "permitlisten",
    "permitopen",
    "permittty",
    "permittunnel",
    "permituserenvironment",
    "permituserrc",
    "perpenaltysource",
    "persourcemaxstartups",
    "persourcenetblocksize",
    "persourcepenalties",
    "persourcepenaltyexemptlist",
    "pidfile",
    "printlastlog",
    "printmotd",
    "pubkeyacceptedalgorithms",
    "pubkeyauthoptions",
    "refuseconnection",
    "rekeylimit",
    "requiredrsasize",
    "revokedkeys",
    "rdomain",
    "securitykeyprovider",
    "setenv",
    "streamlocalbindmask",
    "streamlocalbindunlink",
    "strictmodes",
    "syslogfacility",
    "tcpkeepalive",
    "trustedusercakeys",
    "unusedconnectiontimeout",
    "usedns",
    "usepam",
    "versionaddendum",
    "x11displayoffset",
    "x11forwarding",
    "x11uselocalhost",
    "xauthlocation",
];

/// `--allow-peer ADDR [--lease-done PATH]`, Breenix's test listener: one
/// peer, for 45 seconds or until PATH exists.
#[cfg(target_os = "breenix")]
pub struct Lease {
    pub peer: Ipv4Addr,
    pub done: Option<PathBuf>,
}

pub struct Settings {
    pub foreground: bool,
    pub test: bool,
    /// The -f file. Without it, the default file is read when it exists.
    pub file: Option<PathBuf>,
    /// -h files, which replace the HostKey lines.
    pub command_keys: Vec<PathBuf>,
    pub command_port: Option<u16>,
    pub port: Option<u16>,
    pub address: Option<(Ipv4Addr, Option<u16>)>,
    pub host_keys: Vec<PathBuf>,
    pub pubkey: bool,
    #[cfg(target_os = "breenix")]
    pub lease: Option<Lease>,
}

impl Settings {
    /// The address and port to listen on.
    #[cfg(any(target_os = "breenix", test))]
    pub fn listen(&self) -> (Ipv4Addr, u16) {
        let port = self.port.unwrap_or(DEFAULT_PORT);
        match (self.command_port, self.address) {
            (Some(port), Some((address, _))) => (address, port),
            (Some(port), None) => (Ipv4Addr::UNSPECIFIED, port),
            (None, Some((address, own))) => (address, own.unwrap_or(port)),
            (None, None) => (Ipv4Addr::UNSPECIFIED, port),
        }
    }

    /// The host key files: -h, else HostKey, else an empty list (the
    /// default key).
    pub fn key_files(&self) -> &[PathBuf] {
        if self.command_keys.is_empty() {
            &self.host_keys
        } else {
            &self.command_keys
        }
    }
}

pub enum Request {
    Serve(Settings),
    Help,
    Version,
    Sftp { target_first: bool },
}

fn usage(first: &[u8]) -> Exit {
    log(&[first], 1);
    report(&[USAGE], 1)
}

fn port_number(value: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(value).ok()?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u16>().ok().filter(|&port| port != 0)
}

pub fn command_line(args: impl Iterator<Item = OsString>) -> Result<Request, Exit> {
    let args: Vec<Vec<u8>> = args.map(OsStringExt::into_vec).collect();
    match args.first().map(Vec::as_slice) {
        Some(b"--help") if args.len() == 1 => return Ok(Request::Help),
        Some(b"--version") if args.len() == 1 => return Ok(Request::Version),
        Some(b"--sftp-server") if args.len() == 1 => {
            return Ok(Request::Sftp {
                target_first: false,
            })
        }
        Some(b"--sftp-server-openssh") if args.len() == 1 => {
            return Ok(Request::Sftp { target_first: true })
        }
        _ => {}
    }
    let mut settings = Settings {
        foreground: false,
        test: false,
        file: None,
        command_keys: Vec::new(),
        command_port: None,
        port: None,
        address: None,
        host_keys: Vec::new(),
        pubkey: true,
        #[cfg(target_os = "breenix")]
        lease: None,
    };
    let mut words = args.into_iter();
    while let Some(word) = words.next() {
        #[cfg(target_os = "breenix")]
        if word == b"--allow-peer" {
            let peer = words.next().unwrap_or_default();
            let peer = std::str::from_utf8(&peer)
                .ok()
                .and_then(|text| text.parse::<Ipv4Addr>().ok())
                .filter(|a| !a.is_unspecified() && !a.is_broadcast() && !a.is_multicast());
            let Some(peer) = peer else {
                return Err(report(
                    &[b"sshd: --allow-peer needs one unicast IPv4 address"],
                    1,
                ));
            };
            settings.lease = Some(Lease { peer, done: None });
            continue;
        }
        #[cfg(target_os = "breenix")]
        if word == b"--lease-done" {
            let path = words.next().map(|p| PathBuf::from(OsString::from_vec(p)));
            match (&mut settings.lease, path) {
                (Some(lease), Some(path)) if path.is_absolute() => lease.done = Some(path),
                _ => {
                    return Err(report(
                        &[b"sshd: --lease-done needs --allow-peer and an absolute path"],
                        1,
                    ))
                }
            }
            continue;
        }
        if word == b"--" {
            if let Some(extra) = words.next() {
                return Err(report(
                    &[&[b"Extra argument ", &extra[..], b"."].concat()],
                    1,
                ));
            }
            break;
        }
        if word.len() < 2 || word[0] != b'-' || word.starts_with(b"--") {
            if word.starts_with(b"--") {
                return Err(usage(b"unknown option -- -"));
            }
            return Err(report(
                &[&[b"Extra argument ", &word[..], b"."].concat()],
                1,
            ));
        }
        let mut index = 1;
        while index < word.len() {
            let flag = word[index];
            index += 1;
            match flag {
                b'D' => settings.foreground = true,
                b'e' => {}
                b't' => settings.test = true,
                b'V' => return Ok(Request::Version),
                b'f' | b'h' | b'p' => {
                    let value = if index < word.len() {
                        word[index..].to_vec()
                    } else if let Some(next) = words.next() {
                        next
                    } else {
                        return Err(usage(
                            &[b"option requires an argument -- ", &[flag][..]].concat(),
                        ));
                    };
                    index = word.len();
                    match flag {
                        b'f' => settings.file = Some(PathBuf::from(OsString::from_vec(value))),
                        b'h' => settings
                            .command_keys
                            .push(PathBuf::from(OsString::from_vec(value))),
                        _ => match port_number(&value) {
                            Some(_) if settings.command_port.is_some() => {
                                return Err(report(&[b"sshd: this server listens on one port"], 1))
                            }
                            Some(port) => settings.command_port = Some(port),
                            None => return Err(report(&[b"Bad port number."], 1)),
                        },
                    }
                }
                _ if UNSUPPORTED_FLAGS.contains(&flag) || UNSUPPORTED_VALUES.contains(&flag) => {
                    return Err(usage(
                        &[b"sshd: unsupported option -- ", &[flag][..]].concat(),
                    ));
                }
                _ => return Err(usage(&[b"unknown option -- ", &[flag][..]].concat())),
            }
        }
    }
    Ok(Request::Serve(settings))
}

/// Bytes as sshd's log shows them: printable ASCII as it is, a backslash
/// doubled, and any other byte as a backslash and three octal digits.
pub fn visible(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x20..=0x7e => out.push(byte),
            _ => out.extend_from_slice(format!("\\{byte:03o}").as_bytes()),
        }
    }
    out
}

fn yes_no(value: &[u8]) -> Option<bool> {
    match value {
        b"yes" => Some(true),
        b"no" => Some(false),
        _ => None,
    }
}

fn address(value: &[u8]) -> Option<(Ipv4Addr, Option<u16>)> {
    let text = std::str::from_utf8(value).ok()?;
    if text == "*" {
        return Some((Ipv4Addr::UNSPECIFIED, None));
    }
    match text.split_once(':') {
        Some((host, port)) => Some((host.parse().ok()?, Some(port_number(port.as_bytes())?))),
        None => Some((text.parse().ok()?, None)),
    }
}

/// Read the configuration file, -f's or the default one when it exists.
pub fn read_file(settings: &mut Settings) -> Result<(), Exit> {
    let (path, required) = match &settings.file {
        Some(path) => (path.clone(), true),
        None => (PathBuf::from(DEFAULT_CONFIG), false),
    };
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            let name = path.as_os_str().as_bytes();
            let reason = bu_diag::file_error(&error);
            return Err(report(&[&[name, b": ", reason.as_bytes()].concat()], 1));
        }
    };
    parse(settings, &path, &text)
}

/// Apply the keyword lines of `text`, the file at `path`.
pub fn parse(settings: &mut Settings, path: &Path, text: &[u8]) -> Result<(), Exit> {
    let name = path.as_os_str().as_bytes();
    let at = |line: usize| [name, format!(" line {line}: ").as_bytes()].concat();
    let mut bad = 0usize;
    let mut problems: Vec<Vec<u8>> = Vec::new();
    for (index, raw) in text.split(|&b| b == b'\n').enumerate() {
        let number = index + 1;
        let line = raw.trim_ascii();
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let split = line
            .iter()
            .position(|&b| b == b'=' || b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let keyword = &line[..split];
        let mut rest = line[split..].trim_ascii_start();
        if let Some(after) = rest.strip_prefix(b"=") {
            rest = after.trim_ascii_start();
        }
        let values: Vec<&[u8]> = rest
            .split(|b| b.is_ascii_whitespace())
            .filter(|w| !w.is_empty())
            .collect();
        let lower = keyword.to_ascii_lowercase();
        let known = matches!(
            lower.as_slice(),
            b"port"
                | b"listenaddress"
                | b"hostkey"
                | b"permitrootlogin"
                | b"passwordauthentication"
                | b"kbdinteractiveauthentication"
                | b"challengeresponseauthentication"
                | b"pubkeyauthentication"
                | b"subsystem"
        );
        if !known {
            let unsupported =
                std::str::from_utf8(&lower).is_ok_and(|word| UNSUPPORTED_KEYWORDS.contains(&word));
            let reason: &[u8] = if unsupported {
                b"Unsupported option "
            } else {
                b"Bad configuration option: "
            };
            problems.push(
                [
                    name,
                    format!(": line {number}: ").as_bytes(),
                    reason,
                    &visible(keyword),
                ]
                .concat(),
            );
            bad += 1;
            continue;
        }
        let Some(&value) = values.first() else {
            problems.push(
                [
                    &at(number)[..],
                    b"no argument after keyword \"",
                    &visible(keyword),
                    b"\"",
                ]
                .concat(),
            );
            bad += 1;
            continue;
        };
        let single = !matches!(lower.as_slice(), b"subsystem");
        if single && values.len() > 1 {
            flush(&problems);
            let garbage = [
                &at(number)[..],
                b"garbage at end of line; \"",
                &visible(values[1]),
                b"\".",
            ]
            .concat();
            return Err(log(&[&garbage], 255));
        }
        let fatal = |message: &[u8]| {
            flush(&problems);
            Err(log(&[&[&at(number)[..], message].concat()], 255))
        };
        match lower.as_slice() {
            b"port" => match port_number(value) {
                Some(port) => settings.port = Some(port),
                None => return fatal(b"Badly formatted port number."),
            },
            b"listenaddress" => match address(value) {
                Some(_) if settings.address.is_some() => {
                    return fatal(b"this server listens on one address")
                }
                Some(found) => settings.address = Some(found),
                None => {
                    return fatal(
                        &[b"invalid IPv4 address \"", &visible(value)[..], b"\"."].concat(),
                    )
                }
            },
            b"hostkey" => settings
                .host_keys
                .push(PathBuf::from(OsString::from_vec(value.to_vec()))),
            // These settings cannot let root log in or offer a password
            // method, which the server lacks; each value is still checked.
            b"permitrootlogin" => {
                if !matches!(
                    value,
                    b"yes"
                        | b"no"
                        | b"prohibit-password"
                        | b"without-password"
                        | b"forced-commands-only"
                ) {
                    return fatal(
                        &[b"unsupported option \"", &visible(value)[..], b"\"."].concat(),
                    );
                }
            }
            b"passwordauthentication"
            | b"kbdinteractiveauthentication"
            | b"challengeresponseauthentication" => {
                if yes_no(value).is_none() {
                    return fatal(
                        &[b"unsupported option \"", &visible(value)[..], b"\"."].concat(),
                    );
                }
            }
            b"pubkeyauthentication" => match yes_no(value) {
                Some(allowed) => settings.pubkey = allowed,
                None => {
                    return fatal(&[b"unsupported option \"", &visible(value)[..], b"\"."].concat())
                }
            },
            // The SFTP server is built in, whatever command the line names.
            // It takes no arguments, so one such as -R (read-only) is refused
            // rather than ignored.
            _ => {
                if value != b"sftp" {
                    return fatal(
                        &[b"unsupported subsystem \"", &visible(value)[..], b"\"."].concat(),
                    );
                }
                if let Some(argument) = values.get(2) {
                    return fatal(
                        &[b"unsupported option \"", &visible(argument)[..], b"\"."].concat(),
                    );
                }
                if values.len() < 2 {
                    problems.push([&at(number)[..], b"Missing subsystem command."].concat());
                    bad += 1;
                }
            }
        }
    }
    flush(&problems);
    if bad > 0 {
        let line = [
            name,
            format!(": terminating, {bad} bad configuration options").as_bytes(),
        ]
        .concat();
        return Err(log(&[&line], 255));
    }
    Ok(())
}

fn flush(problems: &[Vec<u8>]) {
    let lines: Vec<&[u8]> = problems.iter().map(Vec::as_slice).collect();
    log(&lines, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        match command_line(std::iter::empty()) {
            Ok(Request::Serve(settings)) => settings,
            _ => panic!("no settings"),
        }
    }

    #[test]
    fn keywords_set_the_listener_and_keys() {
        let mut s = settings();
        let text = b"# comment\n\nPORT 2222\nlistenaddress=127.0.0.1\nHostKey /k\nPubkeyAuthentication no\nSubsystem sftp internal-sftp\n";
        assert!(parse(&mut s, Path::new("c"), text).is_ok());
        assert_eq!(s.listen(), (Ipv4Addr::LOCALHOST, 2222));
        assert_eq!(s.key_files(), [PathBuf::from("/k")]);
        assert!(!s.pubkey);
    }

    #[test]
    fn command_line_port_and_keys_win() {
        let Ok(Request::Serve(mut s)) = command_line(
            ["-Dt", "-p2200", "-h", "/a"]
                .map(OsString::from)
                .into_iter(),
        ) else {
            panic!("refused")
        };
        assert!(parse(&mut s, Path::new("c"), b"Port 22\nHostKey /b\n").is_ok());
        assert!(s.foreground && s.test);
        assert_eq!(s.listen(), (Ipv4Addr::UNSPECIFIED, 2200));
        assert_eq!(s.key_files(), [PathBuf::from("/a")]);
    }

    #[test]
    fn bad_and_unsupported_keywords_are_refused() {
        for text in [
            &b"Bogus yes\n"[..],
            b"X11Forwarding yes\n",
            b"Port\n",
            b"Port 0\n",
            b"Port 22 23\n",
            b"Subsystem sftp internal-sftp -R\n",
            b"Subsystem sftp /usr/lib/sftp-server -u 077\n",
        ] {
            let mut s = settings();
            assert!(matches!(
                parse(&mut s, Path::new("c"), text),
                Err(Exit(255))
            ));
        }
    }

    #[test]
    fn diagnostics_show_other_bytes_in_octal() {
        assert_eq!(visible(b"a\xffb\\\n"), b"a\\377b\\\\\\012");
    }
}
