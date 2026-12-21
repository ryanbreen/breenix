//! IPv4 transfers over HTTP, HTTPS, FTP, and TFTP. Only a command-line URL
//! selects credentials.
#![forbid(unsafe_code)]
mod ftp;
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
const HELP: &str = "Usage: curl [OPTIONS] URL ...
Transfer over HTTP, HTTPS, FTP, or TFTP using IPv4. Write what arrives to
stdout by default.
 -o FILE, -O     save as FILE or the last path component
 --create-dirs   make missing output directories
 -C -            resume from the local file size
 -L, -f          follow redirects or fail on HTTP errors
 -s, -S, -v      silence diagnostics, retain errors, or show transfer details
 -I, -i, -D FILE request headers only, include headers, or save them
 -X VERB, -H H   select a method or supply a request header
 -d DATA, -G     submit data (use @FILE to read it) or put it in the query
 -T FILE         send FILE (- for stdin): HTTP PUT, FTP STOR, or a TFTP
                 write; a URL ending in / gets the file's name
 -l              list only the names in an FTP directory
 -r A-B          fetch only bytes A to B
 -u USER:PASS    send credentials only to the original origin
 -n, --netrc     read the initial login from .netrc
 --digest        require a Digest challenge before sending credentials
 -k              skip certificate checks (unsafe)
 -w FORMAT       print transfer information such as %{http_code}";

const OPTIONS: &[Spec] = &[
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
    Spec::new("get", Some('G'), Flag),
    Spec::new("range", Some('r'), Required),
    Spec::new("upload-file", Some('T'), Required),
    Spec::new("list-only", Some('l'), Flag),
    Spec::new("user", Some('u'), Required),
    Spec::new("user-agent", Some('A'), Required),
    Spec::new("referer", Some('e'), Required),
    Spec::new("cookie", Some('b'), Required),
    Spec::new("netrc", Some('n'), Flag),
    Spec::new("netrc-file", None, Required),
    Spec::new("netrc-optional", None, Flag),
    Spec::new("digest", None, Flag),
    Spec::new("basic", None, Flag),
    Spec::new("anyauth", None, Flag),
    Spec::new("insecure", Some('k'), Flag),
    Spec::new("resolve", None, Required),
    Spec::new("write-out", Some('w'), Required),
    Spec::new("connect-timeout", None, Required),
    Spec::new("max-time", Some('m'), Required),
    Spec::new("verbose", Some('v'), Flag),
    Spec::new("output", Some('o'), Required),
    Spec::new("create-dirs", None, Flag),
    Spec::new("continue-at", Some('C'), Required),
    Spec::new("remote-name", Some('O'), Flag),
    Spec::new("url", None, Required),
    Spec::new("http1.1", None, Flag),
    Spec::new("help", Some('h'), Optional),
    Spec::new("version", Some('V'), Flag),
];

struct Options<'a>(bu_opt::Parsed<'a>);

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
    fn auth(&self, url: &Url) -> Result<Auth> {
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
        let login = if let Some((u, p)) = supplied {
            Login::new(
                None,
                Some(&OsStr::from_bytes(&u).to_owned()),
                Some(&OsStr::from_bytes(&p).to_owned()),
            )
        } else {
            Login::new(url.login.as_deref(), None, None)
        }
        .map_err(|_| BAD)?;
        let mut auth = Auth::new(url.clone(), login);
        if !self.has("digest") && !self.has("anyauth") {
            auth.start_basic().map_err(|_| BAD)?
        }
        Ok(auth)
    }
    fn data(&self) -> Result<Option<Vec<u8>>> {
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
        Ok(data)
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
fn parse(args: &[OsString]) -> std::result::Result<Options<'_>, OsString> {
    let mut parsed = bu_opt::Parsed::default();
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
        let part = bu_opt::parse_native(OPTIONS, group, false, |_| false)?;
        let last = group.last().unwrap().as_os_str();
        // A required option argument can itself be a literal "--".
        literal = last == "--"
            && !part
                .options
                .last()
                .and_then(|o| o.value)
                .is_some_and(|v| std::ptr::eq(v, last));
        for option in part.options {
            if option.name == "url" {
                parsed.operands.push(option.value.unwrap());
            } else {
                parsed.options.push(option);
            }
        }
        parsed.operands.extend(part.operands);
    }
    Ok(Options(parsed))
}
fn run(args: &[OsString]) -> Result<u8> {
    let opts = parse(args).map_err(|e| {
        let _ = io::stderr().write_all(e.as_bytes());
        eprintln!();
        (2, "use --help for the option list")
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
    // An upload is a PUT, so -d (POST) or -I (HEAD) beside it is refused,
    // with the reference's warning, which -s silences.
    if opts.has("upload-file") {
        let other = if data.is_some() {
            Some("POST (-d, --data)")
        } else if opts.has("head") {
            Some("HEAD (-I, --head)")
        } else {
            None
        };
        if let Some(other) = other {
            if !opts.has("silent") {
                eprintln!(
                    "Warning: You can only select one HTTP request method! You asked for both PUT \n\
                     Warning: (-T, --upload-file) and {other}."
                );
            }
            return Ok(2);
        }
    }
    let mut outputs = opts
        .0
        .options
        .iter()
        .filter(|o| matches!(o.name, "output" | "remote-name"));
    let mut status = None;
    let mut dump = None;
    for raw in &opts.0.operands {
        let output = outputs.next().map(|o| o.value);
        status = Some(
            match transfer::fetch(&opts, raw.as_bytes(), output, data.as_deref(), &mut dump) {
                Ok(()) => 0,
                Err((code, msg)) => {
                    if !opts.has("silent") || opts.has("show-error") {
                        eprintln!("curl: ({code}) {msg}")
                    }
                    code
                }
            },
        )
    }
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
