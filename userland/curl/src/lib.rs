//! IPv4 transfers over HTTP, HTTPS, FTP, and TFTP. Only a command-line URL
//! selects credentials.
#![forbid(unsafe_code)]
mod config;
mod form;
mod ftp;
mod route;
mod transfer;
use bu_http::{
    auth::{Auth, Login},
    url::{split, Url},
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::ExitCode,
};
type Error = (u8, &'static str);
type Result<T> = std::result::Result<T, Error>;
const BAD: Error = (2, "invalid option argument");
const WRITE: Error = (23, "Failed writing received data");
/// An error whose text names something. The few that a run makes stay in
/// memory until it ends.
fn message(code: u8, text: String) -> Error {
    (code, text.leak())
}
const HELP: &str = "Usage: curl [OPTIONS] URL ...
Transfer over HTTP, HTTPS, FTP, or TFTP using IPv4. Write what arrives to
stdout by default.
 -K FILE, -q     read options from FILE, or skip .curlrc (-q comes first)
 -o FILE, -O     save as FILE or the last path component
 --remote-name-all, -J
                 do so for every URL, or use the name the server gives
 --output-dir D  save files in D (--create-dirs makes directories)
 -R, -z TIME     keep the server's file time, or fetch only what is newer
 -C -            resume from the local file size (or from an offset)
 -L, -f          follow redirects or fail on HTTP errors
 -s, -S, -v      silence diagnostics, retain errors, or show transfer details
 -I, -i, -D FILE request headers only, include headers, or save them
 -X VERB, -H H   select a method or supply a request header
 -d DATA, -G     submit data (use @FILE to read it) or put it in the query
 -F NAME=VALUE   submit a multipart form (use @FILE to attach a file)
 --json DATA     submit JSON
 -b DATA, -c F   send cookies (or those in a file), or save them to F
 --compressed    accept a compressed body and decompress it
 -T FILE         send FILE (- for stdin): HTTP PUT, FTP STOR, or a TFTP
                 write; a URL ending in / gets the file's name
 -l              list only the names in an FTP directory
 -r A-B          fetch only bytes A to B
 -u USER:PASS    send credentials only to the original origin
 -n, --netrc     read the initial login from .netrc
 --digest        require a Digest challenge before sending credentials
 --oauth2-bearer TOKEN
                 send a bearer token
 --cacert FILE   trust the certificate authorities in FILE
 -k              skip certificate checks (unsafe)
 --proto LIST    allow only the listed protocols, as in =https
 -x HOST:PORT    use an HTTP proxy (--noproxy LIST names exceptions)
 --connect-to, --resolve
                 connect somewhere else than the URL says
 -m, --connect-timeout SECONDS
                 limit the transfer, or the time to connect
 --limit-rate N  transfer at most N bytes a second
 --retry N       try again after a passing failure
 -g, -N          keep braces in the URL, or do not buffer output
 -w FORMAT       print transfer information such as %{http_code}";

const OPTIONS: &[Spec] = &[
    Spec::new("disable", Some('q'), Flag),
    Spec::new("config", Some('K'), Required),
    Spec::new("ipv4", Some('4'), Flag),
    Spec::new("head", Some('I'), Flag),
    Spec::new("include", Some('i'), Flag),
    Spec::new("dump-header", Some('D'), Required),
    Spec::new("silent", Some('s'), Flag),
    Spec::new("show-error", Some('S'), Flag),
    Spec::new("fail", Some('f'), Flag),
    Spec::new("fail-with-body", None, Flag),
    Spec::new("location", Some('L'), Flag),
    Spec::new("max-redirs", None, Required),
    Spec::new("request", Some('X'), Required),
    Spec::new("header", Some('H'), Required),
    Spec::new("data", Some('d'), Required),
    Spec::new("data-raw", None, Required),
    Spec::new("data-binary", None, Required),
    Spec::new("data-ascii", None, Required),
    Spec::new("data-urlencode", None, Required),
    Spec::new("json", None, Required),
    Spec::new("form", Some('F'), Required),
    Spec::new("form-string", None, Required),
    Spec::new("get", Some('G'), Flag),
    Spec::new("range", Some('r'), Required),
    Spec::new("upload-file", Some('T'), Required),
    Spec::new("list-only", Some('l'), Flag),
    Spec::new("user", Some('u'), Required),
    Spec::new("user-agent", Some('A'), Required),
    Spec::new("referer", Some('e'), Required),
    Spec::new("cookie", Some('b'), Required),
    Spec::new("cookie-jar", Some('c'), Required),
    Spec::new("compressed", None, Flag),
    Spec::new("time-cond", Some('z'), Required),
    Spec::new("location-trusted", None, Flag),
    Spec::new("oauth2-bearer", None, Required),
    Spec::new("netrc", Some('n'), Flag),
    Spec::new("netrc-file", None, Required),
    Spec::new("netrc-optional", None, Flag),
    Spec::new("digest", None, Flag),
    Spec::new("basic", None, Flag),
    Spec::new("anyauth", None, Flag),
    Spec::new("insecure", Some('k'), Flag),
    Spec::new("cacert", None, Required),
    Spec::new("tlsv1.2", None, Flag),
    Spec::new("tlsv1.3", None, Flag),
    Spec::new("proto", None, Required),
    Spec::new("proto-redir", None, Required),
    Spec::new("resolve", None, Required),
    Spec::new("connect-to", None, Required),
    Spec::new("proxy", Some('x'), Required),
    Spec::new("proxy-user", Some('U'), Required),
    Spec::new("noproxy", None, Required),
    Spec::new("retry", None, Required),
    Spec::new("retry-delay", None, Required),
    Spec::new("retry-max-time", None, Required),
    Spec::new("retry-all-errors", None, Flag),
    Spec::new("retry-connrefused", None, Flag),
    Spec::new("limit-rate", None, Required),
    Spec::new("no-progress-meter", None, Flag),
    Spec::new("no-buffer", Some('N'), Flag),
    Spec::new("write-out", Some('w'), Required),
    Spec::new("connect-timeout", None, Required),
    Spec::new("max-time", Some('m'), Required),
    Spec::new("verbose", Some('v'), Flag),
    Spec::new("output", Some('o'), Required),
    Spec::new("create-dirs", None, Flag),
    Spec::new("continue-at", Some('C'), Required),
    Spec::new("remote-name", Some('O'), Flag),
    Spec::new("remote-name-all", None, Flag),
    Spec::new("remote-header-name", Some('J'), Flag),
    Spec::new("remote-time", Some('R'), Flag),
    Spec::new("output-dir", None, Required),
    Spec::new("globoff", Some('g'), Flag),
    Spec::new("url", None, Required),
    Spec::new("http1.1", None, Flag),
    Spec::new("help", Some('h'), Optional),
    Spec::new("version", Some('V'), Flag),
];

struct Options<'a>(bu_opt::Parsed<'a>);

/// What a request sends, and its media type. An upload has none.
struct Payload {
    bytes: Vec<u8>,
    kind: Option<Vec<u8>>,
}

fn password() -> io::Result<Vec<u8>> {
    use std::{io::BufRead, os::fd::AsFd};
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    let saved = bu_sys::terminal_attributes(tty.as_fd())?;
    let mut hidden = saved;
    hidden.c_lflag &= !bu_sys::screen::ECHO;
    let mut pass = Vec::new();
    tty.write_all(b"Password: ")?;
    bu_sys::set_terminal_attributes(tty.as_fd(), bu_sys::terminal::TCSAFLUSH, &hidden)?;
    let result = io::BufReader::new(&tty).read_until(10, &mut pass);
    bu_sys::set_terminal_attributes(tty.as_fd(), bu_sys::terminal::TCSANOW, &saved)?;
    tty.write_all(b"\n")?;
    if result? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if pass.last() == Some(&10) {
        pass.pop();
    }
    Ok(pass)
}
impl Options<'_> {
    fn has(&self, key: &str) -> bool {
        self.0.options.iter().any(|o| o.name == key)
    }
    fn get(&self, key: &str) -> Option<&[u8]> {
        self.0
            .options
            .iter()
            .rev()
            .find(|o| o.name == key)?
            .value
            .map(OsStrExt::as_bytes)
    }
    /// Every value of an option that can be repeated.
    fn all<'s>(&'s self, key: &'s str) -> impl Iterator<Item = &'s [u8]> {
        let options = self.0.options.iter().filter(move |o| o.name == key);
        options.filter_map(|o| o.value.map(OsStrExt::as_bytes))
    }
    fn number(&self, key: &str) -> Result<Option<u64>> {
        let Some(text) = self.get(key) else {
            return Ok(None);
        };
        let number = std::str::from_utf8(text).ok().and_then(|n| n.parse().ok());
        let wrong = || format!("option --{key}: expected a proper numerical parameter");
        number.map(Some).ok_or_else(|| message(2, wrong()))
    }
    /// Bytes a second, from --limit-rate.
    fn rate(&self) -> Result<Option<u64>> {
        let Some(text) = self.get("limit-rate") else {
            return Ok(None);
        };
        let end = text.iter().take_while(|b| b.is_ascii_digit()).count();
        let shift = match &text[end..] {
            b"" | b"b" | b"B" => Some(0),
            b"k" | b"K" => Some(10),
            b"m" | b"M" => Some(20),
            b"g" | b"G" => Some(30),
            _ => None,
        };
        let number = std::str::from_utf8(&text[..end]).ok();
        number
            .and_then(|n| n.parse::<u64>().ok()?.checked_mul(1 << shift?))
            .map(Some)
            .ok_or((2, "option --limit-rate: is badly used here"))
    }
    /// Notes about the options and retries. Errors have their own rule.
    fn warn(&self, text: &str) {
        if !self.has("silent") {
            eprintln!("Warning: {text}");
        }
    }
    fn complain(&self, (code, text): Error) {
        if !self.has("silent") || self.has("show-error") {
            eprintln!("curl: ({code}) {text}")
        }
    }
    fn login(&self, url: &Url) -> Result<Option<Login>> {
        let mut supplied = None;
        if let Some(user) = self.get("user") {
            let (u, p) = split(user, b':');
            let secret = if user.contains(&b':') {
                p.to_vec()
            } else {
                password().map_err(|_| (2, "cannot read password from terminal"))?
            };
            supplied = Some((u.to_vec(), secret));
        } else if self.has("netrc") || self.has("netrc-file") || self.has("netrc-optional") {
            let path = self
                .get("netrc-file")
                .map(|p| PathBuf::from(OsStr::from_bytes(p)))
                .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".netrc")));
            let data = path.and_then(|p| std::fs::read(p).ok());
            supplied = data
                .as_deref()
                .and_then(|bytes| credentials(bytes, &url.host));
            if data.is_none() && !self.has("netrc-optional") {
                return Err((26, "cannot read netrc"));
            }
        }
        if let Some((u, p)) = supplied {
            Login::new(
                None,
                Some(&OsStr::from_bytes(&u).to_owned()),
                Some(&OsStr::from_bytes(&p).to_owned()),
            )
        } else {
            Login::new(url.login.as_deref(), None, None)
        }
        .map_err(|_| BAD)
    }
    /// A login for one origin: the first, or with --location-trusted another.
    fn auth(&self, url: &Url, login: Option<Login>) -> Result<Auth> {
        let mut auth = Auth::new(url.clone(), login);
        if !self.has("digest") && !self.has("anyauth") {
            auth.start_basic().map_err(|_| BAD)?
        }
        Ok(auth)
    }
    fn data(&self) -> Result<Option<Payload>> {
        let mut data: Option<Vec<u8>> = None;
        for o in &self.0.options {
            if !matches!(
                o.name,
                "data" | "data-raw" | "data-ascii" | "data-binary" | "data-urlencode" | "json"
            ) {
                continue;
            }
            let raw = o.value.unwrap().as_bytes();
            let buf = data.get_or_insert_with(Vec::new);
            if !buf.is_empty() && o.name != "json" {
                buf.push(b'&')
            }
            if o.name == "data-urlencode" {
                let (name, value) = split(raw, b'=');
                let bytes = if raw.contains(&b'=') {
                    if !name.is_empty() {
                        buf.extend(name);
                        buf.push(b'=')
                    }
                    value.to_vec()
                } else if raw.contains(&b'@') {
                    let (name, file) = split(raw, b'@');
                    if !name.is_empty() {
                        buf.extend(name);
                        buf.push(b'=')
                    }
                    read(file)?
                } else {
                    raw.to_vec()
                };
                for b in bytes {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        buf.push(b)
                    } else if b == b' ' {
                        buf.push(b'+')
                    } else {
                        buf.extend(format!("%{b:02X}").bytes())
                    }
                }
            } else if o.name != "data-raw" && raw.starts_with(b"@") {
                let mut bytes = read(&raw[1..])?;
                if matches!(o.name, "data" | "data-ascii") {
                    bytes.retain(|b| !matches!(b, 0 | 10 | 13))
                }
                buf.extend(bytes)
            } else {
                buf.extend(raw)
            }
        }
        let kind = if self.has("json") {
            b"application/json".as_slice()
        } else {
            b"application/x-www-form-urlencoded"
        };
        Ok(data.map(|bytes| Payload {
            bytes,
            kind: Some(kind.to_vec()),
        }))
    }
}
fn read(path: &[u8]) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if path == b"-" {
        io::stdin().read_to_end(&mut data).map(|_| data)
    } else {
        std::fs::read(OsStr::from_bytes(path))
    }
    .map_err(|_| (26, "cannot read input"))
}

fn token(data: &mut &[u8]) -> Option<Vec<u8>> {
    loop {
        *data = data.trim_ascii_start();
        if !data.starts_with(b"#") {
            break;
        }
        *data = split(data, b'\n').1;
    }
    if data.is_empty() {
        return None;
    }
    if let Some(mut s) = data.strip_prefix(b"\"") {
        let mut result = Vec::new();
        while let Some((&ch, tail)) = s.split_first() {
            s = tail;
            match ch {
                b'"' => {
                    *data = s;
                    return Some(result);
                }
                b'\\' => {
                    let (&ch, tail) = s.split_first()?;
                    s = tail;
                    result.push(match ch {
                        b'n' => 10,
                        b'r' => 13,
                        b't' => 9,
                        _ => ch,
                    });
                }
                _ => result.push(ch),
            }
        }
        *data = &[];
        return None;
    }
    let end = data
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(data.len());
    let (word, tail) = data.split_at(end);
    *data = tail;
    Some(word.to_vec())
}
fn credentials(mut data: &[u8], host: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut selected = false;
    let mut login = None;
    let mut password = None;
    while let Some(key) = token(&mut data) {
        match key.as_slice() {
            b"machine" | b"default" => {
                selected = key == b"default" || token(&mut data)?.eq_ignore_ascii_case(host);
                login = None;
                password = None;
            }
            b"login" => login = Some(token(&mut data)?),
            b"password" => password = Some(token(&mut data)?),
            b"account" => {
                token(&mut data)?;
            }
            b"macdef" => {
                token(&mut data)?;
                data = split(data, b'\n').1;
                while !data.is_empty() {
                    let (line, rest) = split(data, b'\n');
                    data = rest;
                    if line.trim_ascii().is_empty() {
                        break;
                    }
                }
            }
            _ => return None,
        }
        if selected && login.is_some() && password.is_some() {
            return Some((login?, password?));
        }
    }
    None
}
/// Options come from the startup file, then from the command line. A file
/// that -K names is read in place.
fn parse(args: &[OsString]) -> std::result::Result<Options<'_>, Fault> {
    let mut parsed = bu_opt::Parsed::default();
    if !config::disabled(args) {
        if let Some(path) = config::startup() {
            include(&path, &mut parsed, 0)?;
        }
    }
    gather(args, &mut parsed, 0)?;
    Ok(Options(parsed))
}
/// What to print before the error itself.
type Fault = (OsString, Error);
fn include(
    name: &OsStr,
    parsed: &mut bu_opt::Parsed<'_>,
    depth: usize,
) -> std::result::Result<(), Fault> {
    const FAILED: Error = (26, "option -K: error encountered when reading a file");
    let unread = || {
        let mut text = OsString::from("curl: cannot read config from '");
        text.push(name);
        text.push("'");
        (text, FAILED)
    };
    if depth > 8 {
        return Err(unread());
    }
    // The options live as long as the command does.
    let words = config::read(name).map_err(|_| unread())?.leak();
    gather(words, parsed, depth + 1).map_err(|(text, _)| (text, FAILED))
}
fn gather<'a>(
    args: &'a [OsString],
    parsed: &mut bu_opt::Parsed<'a>,
    depth: usize,
) -> std::result::Result<(), Fault> {
    // End each group at the first possible operand. The option parser decides
    // whether that word is a URL or a value consumed by the preceding option.
    let mut literal = false;
    for group in args.split_inclusive(|a| !a.as_bytes().starts_with(b"-") || a == "-" || a == "--")
    {
        if literal {
            parsed
                .operands
                .extend(group.iter().map(OsString::as_os_str));
            continue;
        }
        let part = bu_opt::parse_native(OPTIONS, group, false, |_| false)
            .map_err(|text| (text, (2, "use --help for the option list")))?;
        let last = group.last().unwrap().as_os_str();
        // A required option argument can itself be a literal "--".
        literal = last == "--"
            && !part
                .options
                .last()
                .and_then(|o| o.value)
                .is_some_and(|v| std::ptr::eq(v, last));
        for option in part.options {
            match (option.name, option.value) {
                ("url", Some(url)) => parsed.operands.push(url),
                ("config", Some(name)) => include(name, parsed, depth)?,
                _ => parsed.options.push(option),
            }
        }
        parsed.operands.extend(part.operands);
    }
    Ok(())
}
fn run(args: &[OsString]) -> Result<u8> {
    let opts = parse(args).map_err(|(text, error)| {
        let _ = io::stderr().write_all(text.as_bytes());
        eprintln!();
        error
    })?;
    if opts.has("help") {
        println!("{HELP}");
        return Ok(0);
    }
    if opts.has("version") {
        println!(
            "{}\nProtocols: ftp http https tftp\nFeatures: IPv4 TLS1.3",
            bu_diag::version_line("curl", env!("CARGO_PKG_VERSION"))
        );
        return Ok(0);
    }
    let data = opts.data()?;
    let form = form::build(&opts)?;
    // -T is a PUT, -I a HEAD, and -d and -F are POSTs of two kinds, so two of
    // them are refused, with the reference's warning, which -s silences.
    const FORM: &str = "multipart formpost (-F, --form)";
    let both = match (opts.has("upload-file"), opts.has("head"), &data, &form) {
        (true, _, Some(_), _) => Some(("PUT", "-T, --upload-file", "POST (-d, --data)")),
        (true, true, ..) => Some(("PUT", "-T, --upload-file", "HEAD (-I, --head)")),
        (true, _, _, Some(_)) => Some(("PUT", "-T, --upload-file", FORM)),
        (_, _, Some(_), Some(_)) => Some(("POST", "-d, --data", FORM)),
        (_, true, _, Some(_)) => Some(("HEAD", "-I, --head", FORM)),
        _ => None,
    };
    if let Some((verb, option, other)) = both {
        opts.warn(&format!(
            "You can only select one HTTP request method! You asked for both {verb} \n\
             Warning: ({option}) and {other}."
        ));
        return Ok(2);
    }
    if opts.has("continue-at") && opts.has("remote-header-name") {
        return Err((
            2,
            "--continue-at and --remote-header-name cannot be combined",
        ));
    }
    let mut outputs = opts
        .0
        .options
        .iter()
        .filter(|o| matches!(o.name, "output" | "remote-name"));
    let mut status = None;
    let mut session = transfer::Session::new(&opts, form.or(data))?;
    for raw in &opts.0.operands {
        let named = opts.has("remote-name-all").then_some(None);
        let output = outputs.next().map(|o| o.value).or(named);
        status = Some(match session.fetch(raw.as_bytes(), output) {
            Ok(()) => 0,
            Err(error) => {
                opts.complain(error);
                error.0
            }
        })
    }
    session.save_cookies();
    status.ok_or((2, "no URL specified"))
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err((code, msg)) => {
            eprintln!("curl: {msg}");
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn netrc_records_do_not_mix() {
        let data=b"machine other login xx password other\nmachine first login n\xff password \"two words\"\nmachine last login z";
        assert_eq!(
            credentials(data, b"FIRST").unwrap(),
            (b"n\xff".to_vec(), b"two words".to_vec())
        );
        assert!(credentials(data, b"last").is_none());
    }
}
