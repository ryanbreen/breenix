//! The command line.
use super::*;
use std::cell::{RefCell, RefMut};

pub(super) const HELP: &str = "Usage: wget [OPTIONS] URL...
Retrieve files over HTTP, HTTPS, or FTP.
  -O, --output-document=FILE   combine downloads in FILE (- for stdout)
  -P, --directory-prefix=DIR   save files below DIR
  -o, --output-file=FILE       write messages to FILE (-a to append)
  -q, --quiet                  silence progress and diagnostics
  -nv, --no-verbose            print one line for each file
  -c, --continue               resume a partial file
  -nc, --no-clobber            skip files that exist
  -i, --input-file=FILE        read one URL per line (- for stdin)
  -4, --inet4-only             connect only to IPv4 addresses
  -S, --server-response        show server replies
  -t, --tries=N                try each file N times (0 or inf for no limit)
  -T, --timeout=TIME           limit each connection and each read to TIME
  -w, --wait=TIME              pause between files (--random-wait varies it)
      --limit-rate=SIZE        receive at most SIZE bytes a second
  -Q, --quota=SIZE             stop -r and -i once SIZE bytes have arrived
      --user=NAME              log in to HTTP and FTP servers as NAME
      --password=WORD          log in with WORD
      --http-user=NAME         use NAME instead of --user for HTTP
      --http-password=WORD     use WORD instead of --password for HTTP
      --auth-no-challenge      send the login before the server asks
      --header=TEXT            send TEXT as a field of each HTTP request
  -U, --user-agent=NAME        identify as NAME (--referer=URL names a page)
      --load-cookies=FILE      start with the cookies in FILE
      --save-cookies=FILE      write the cookies to FILE at the end
      --compression=TYPE       accept gzip (auto, gzip, or none)
      --content-disposition    take the file name that the server gives
      --trust-server-names     take the file name that a redirect ends at
  -r, --recursive              follow links to depth five
  -l, --level=DEPTH            follow links to DEPTH (0 or inf for no limit)
  -p, --page-requisites        fetch the images and style sheets of a page
  -k, --convert-links          make saved pages link to saved files
  -K, --backup-converted       keep converted files as FILE.orig
  -E, --adjust-extension       end names of pages in .html or .css
  -A, -R LIST                  save only, or never, files with these suffixes
  -I, -X LIST                  follow links only into, or never into, these
                               directories
  -H, --span-hosts             follow links to other hosts (-D LIST for some)
  -np, --no-parent             stay under the starting directory
  -nd, -nH, --cut-dirs=N       make no directories, or fewer of them
  -N, --timestamping           skip unchanged files
  -m, --mirror                 recurse without a depth limit and timestamp files
      --spider                 check availability without saving files
      --post-data=DATA         send DATA with POST to each HTTP URL
      --post-file=FILE         send the contents of FILE with POST instead
      --method=VERB            send VERB, with --body-data or --body-file
      --ca-certificate=FILE    trust the authorities in FILE
      --no-check-certificate   disable TLS identity checks (unsafe)";

/// What each long option is called for short, and whether it takes a value.
const TABLE: &[(&str, &str, bool)] = &[
    ("accept", "A", true),
    ("adjust-extension", "E", false),
    ("append-output", "a", true),
    ("auth-no-challenge", "", false),
    ("backup-converted", "K", false),
    ("body-data", "", true),
    ("body-file", "", true),
    ("ca-certificate", "", true),
    ("compression", "", true),
    ("connect-timeout", "", true),
    ("content-disposition", "", false),
    ("continue", "c", false),
    ("convert-links", "k", false),
    ("cut-dirs", "", true),
    ("directory-prefix", "P", true),
    ("domains", "D", true),
    ("exclude-directories", "X", true),
    ("exclude-domains", "", true),
    ("force-directories", "x", false),
    ("header", "", true),
    ("help", "h", false),
    ("http-password", "", true),
    ("http-user", "", true),
    ("include-directories", "I", true),
    ("inet4-only", "4", false),
    ("input-file", "i", true),
    ("keep-session-cookies", "", false),
    ("level", "l", true),
    ("limit-rate", "", true),
    ("load-cookies", "", true),
    ("max-redirect", "", true),
    ("method", "", true),
    ("mirror", "m", false),
    ("no-cache", "", false),
    ("no-check-certificate", "", false),
    ("no-clobber", "nc", false),
    ("no-cookies", "", false),
    ("no-directories", "nd", false),
    ("no-host-directories", "nH", false),
    ("no-parent", "np", false),
    ("no-verbose", "nv", false),
    ("output-document", "O", true),
    ("output-file", "o", true),
    ("page-requisites", "p", false),
    ("password", "", true),
    ("post-data", "", true),
    ("post-file", "", true),
    ("quiet", "q", false),
    ("quota", "Q", true),
    ("random-wait", "", false),
    ("read-timeout", "", true),
    ("recursive", "r", false),
    ("referer", "", true),
    ("reject", "R", true),
    ("relative", "L", false),
    ("retry-on-http-error", "", true),
    ("save-cookies", "", true),
    ("server-response", "S", false),
    ("span-hosts", "H", false),
    ("spider", "", false),
    ("timeout", "T", true),
    ("timestamping", "N", false),
    ("tries", "t", true),
    ("trust-server-names", "", false),
    ("user", "", true),
    ("user-agent", "U", true),
    ("verbose", "v", false),
    ("version", "V", false),
    ("wait", "w", true),
    ("waitretry", "", true),
];

#[derive(Default)]
pub(super) struct Options {
    pub output: Option<OsString>,
    pub input: Option<OsString>,
    pub quiet: bool,
    /// -nv: a line for each file, and nothing more.
    pub terse: bool,
    pub resume: bool,
    pub recursive: bool,
    pub no_parent: bool,
    pub timestamp: bool,
    pub mirror: bool,
    pub spider: bool,
    pub insecure: bool,
    pub show: bool,
    /// Link depth. The default is five, and 0 means unlimited.
    pub level: Option<usize>,
    /// Bytes, or 0 for unlimited.
    pub quota: u64,
    pub user: Option<OsString>,
    pub password: Option<OsString>,
    pub http_user: Option<OsString>,
    pub http_password: Option<OsString>,
    /// Send the login with the first request.
    pub eager: bool,
    /// The body of a POST, given inline or named as a file.
    pub post_data: Option<OsString>,
    pub post_file: Option<OsString>,
    /// The verb of --method, with its body.
    pub method: Option<Vec<u8>>,
    pub body_data: Option<OsString>,
    pub body_file: Option<OsString>,
    pub headers: Vec<(Vec<u8>, Vec<u8>)>,
    pub agent: Option<OsString>,
    pub referer: Option<OsString>,
    pub fresh: bool,
    pub decode: bool,
    pub authority: Option<OsString>,
    pub prefix: Option<OsString>,
    /// Some(true) for -x, and Some(false) for -nd.
    pub directories: Option<bool>,
    pub no_host: bool,
    pub cut: usize,
    pub accept: Vec<Vec<u8>>,
    pub reject: Vec<Vec<u8>>,
    pub include: Vec<Vec<u8>>,
    pub exclude: Vec<Vec<u8>>,
    pub span: bool,
    pub domains: Vec<Vec<u8>>,
    pub other_domains: Vec<Vec<u8>>,
    pub relative: bool,
    pub requisites: bool,
    pub convert: bool,
    pub backup: bool,
    pub adjust: bool,
    pub no_clobber: bool,
    pub given_name: bool,
    pub last_name: bool,
    pub redirects: Option<usize>,
    pub ipv4: bool,
    /// Tries for each file, where 0 means unlimited.
    pub tries: Option<u64>,
    /// The longest pause before another try, in seconds.
    pub retry_wait: Option<Duration>,
    pub retry_codes: Vec<u16>,
    pub connect_timeout: Option<Duration>,
    pub read_timeout: Option<Duration>,
    pub wait: Option<Duration>,
    pub random_wait: bool,
    /// Bytes a second, or 0 for unlimited.
    pub rate: u64,
    pub load_cookies: Option<OsString>,
    pub save_cookies: Option<OsString>,
    pub keep_session: bool,
    pub no_cookies: bool,
    /// The command line has one URL.
    pub single: bool,
    pub log: Option<(OsString, bool)>,
    pub messages: Messages,
    pub cookies: Cookies,
}

/// Where messages go: a file, or standard error.
#[derive(Default)]
pub(super) struct Messages(Option<File>);
impl Messages {
    pub fn writer(&self) -> Box<dyn Write + '_> {
        match &self.0 {
            Some(file) => Box::new(file),
            None => Box::new(io::stderr().lock()),
        }
    }
}

/// The cookies of the whole run.
pub(super) struct Cookies(RefCell<Jar>);
impl Default for Cookies {
    fn default() -> Self {
        Self(RefCell::new(Jar::new(Dialect::Wget)))
    }
}
impl Cookies {
    pub fn jar(&self) -> RefMut<'_, Jar> {
        self.0.borrow_mut()
    }
}

/// A verb with the body that goes along.
type Submission<'a> = (&'a [u8], Option<Vec<u8>>);

/// A file with the body to send that cannot be read: GNU's message stands
/// alone, and the exit status is 3.
#[derive(Debug)]
pub(super) struct BodyFile(String);
impl std::fmt::Display for BodyFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for BodyFile {}

fn invalid() -> io::Error {
    io::Error::other("invalid option or missing argument\nTry 'wget --help' for usage.")
}
/// A byte count with an optional fraction and a binary suffix.
pub(super) fn size(spec: &[u8]) -> Option<u64> {
    if spec == b"inf" {
        return Some(0);
    }
    let (number, unit) = match spec.split_last()? {
        (b'k' | b'K', number) => (number, 1u64 << 10),
        (b'm' | b'M', number) => (number, 1 << 20),
        (b'g' | b'G', number) => (number, 1 << 30),
        (b't' | b'T', number) => (number, 1 << 40),
        _ => (spec, 1),
    };
    let (whole, part) = split(number, b'.');
    if whole.len() + part.len() == 0 || !whole.iter().chain(part).all(u8::is_ascii_digit) {
        return None;
    }
    let whole = whole.iter().try_fold(0u64, |n, b| {
        n.checked_mul(10)?.checked_add(u64::from(b - b'0'))
    })?;
    let part = part
        .iter()
        .rev()
        .fold(0.0, |n, b| (n + f64::from(b - b'0')) / 10.0);
    whole
        .checked_mul(unit)?
        .checked_add((part * unit as f64) as u64)
}
/// Seconds, or minutes, hours, or days with a suffix. Zero is no limit.
fn period(spec: &[u8]) -> Option<Duration> {
    let (number, unit) = match spec.split_last()? {
        (b's', number) => (number, 1.0),
        (b'm', number) => (number, 60.0),
        (b'h', number) => (number, 3600.0),
        (b'd', number) => (number, 86400.0),
        _ => (spec, 1.0),
    };
    let plain = number.iter().all(|b| b.is_ascii_digit() || *b == b'.');
    let number: f64 = std::str::from_utf8(number).ok()?.parse().ok()?;
    Duration::try_from_secs_f64(number * unit)
        .ok()
        .filter(|_| plain)
}
fn number<T: std::str::FromStr>(spec: &[u8]) -> Option<T> {
    std::str::from_utf8(spec).ok()?.parse().ok()
}
fn list(spec: &[u8], out: &mut Vec<Vec<u8>>) {
    let words = spec.split(|b| *b == b',').map(<[u8]>::trim_ascii);
    out.extend(words.filter(|w| !w.is_empty()).map(<[u8]>::to_vec));
}

/// The entry for a long name or for an abbreviation that fits no other.
fn long(name: &[u8]) -> Result<&'static (&'static str, &'static str, bool)> {
    if let Some(entry) = TABLE.iter().find(|(long, ..)| long.as_bytes() == name) {
        return Ok(entry);
    }
    let mut fits = TABLE.iter().filter(|e| e.0.as_bytes().starts_with(name));
    match (fits.next(), fits.next()) {
        (Some(entry), None) if !name.is_empty() => Ok(entry),
        _ => Err(invalid()),
    }
}

impl Options {
    fn flag(&mut self, name: &str) -> Result<()> {
        match name {
            "adjust-extension" => self.adjust = true,
            "auth-no-challenge" => self.eager = true,
            "backup-converted" => self.backup = true,
            "content-disposition" => self.given_name = true,
            "continue" => self.resume = true,
            "convert-links" => self.convert = true,
            "force-directories" => self.directories = Some(true),
            "inet4-only" => self.ipv4 = true,
            "keep-session-cookies" => self.keep_session = true,
            // GNU's -m stands for -r -N -l inf, so a later -l changes the depth.
            "mirror" => {
                self.mirror = true;
                self.level = Some(0);
            }
            "no-cache" => self.fresh = true,
            "no-check-certificate" => self.insecure = true,
            "no-clobber" => self.no_clobber = true,
            "no-cookies" => self.no_cookies = true,
            "no-directories" => self.directories = Some(false),
            "no-host-directories" => self.no_host = true,
            "no-parent" => self.no_parent = true,
            "no-verbose" => self.terse = true,
            "page-requisites" => self.requisites = true,
            "quiet" => self.quiet = true,
            "random-wait" => self.random_wait = true,
            "recursive" => self.recursive = true,
            "relative" => self.relative = true,
            "server-response" => self.show = true,
            "span-hosts" => self.span = true,
            "spider" => self.spider = true,
            "timestamping" => self.timestamp = true,
            "trust-server-names" => self.last_name = true,
            "verbose" => (self.quiet, self.terse) = (false, false),
            _ => return Err(invalid()),
        }
        Ok(())
    }
    /// Store the value of an option that takes one.
    fn value(&mut self, name: &str, value: OsString) -> Result<()> {
        let raw = value.as_bytes();
        let wrong = |what: &str, end: &str| {
            let value = bu_quote::locale(&value);
            io::Error::other(format!("--{name}: Invalid {what} {value}{end}"))
        };
        let time = || period(raw).ok_or_else(|| wrong("time period", ""));
        let bytes = || size(raw).ok_or_else(|| wrong("byte value", ""));
        let count = || match raw {
            b"inf" => Ok(0),
            _ => number(raw).ok_or_else(|| wrong("number", ".")),
        };
        match name {
            "accept" => list(raw, &mut self.accept),
            "append-output" => self.log = Some((value, true)),
            "body-data" => self.body_data = Some(value),
            "body-file" => self.body_file = Some(value),
            "ca-certificate" => self.authority = Some(value),
            "compression" => {
                self.decode = match raw {
                    b"auto" | b"gzip" => true,
                    b"none" => false,
                    _ => return Err(wrong("value", ".")),
                }
            }
            "connect-timeout" => self.connect_timeout = Some(time()?),
            "cut-dirs" => self.cut = count()?,
            "directory-prefix" => self.prefix = Some(value),
            "domains" => list(raw, &mut self.domains),
            "exclude-directories" => list(raw, &mut self.exclude),
            "exclude-domains" => list(raw, &mut self.other_domains),
            "header" => {
                let (key, text) = split(raw, b':');
                let text = text.trim_ascii();
                if raw.is_empty() {
                    self.headers.clear();
                } else if !raw.contains(&b':')
                    || !bu_http::token(key)
                    || text.iter().any(|b| b.is_ascii_control() && *b != b'\t')
                {
                    return Err(wrong("header", "."));
                } else {
                    self.headers.push((key.to_vec(), text.to_vec()));
                }
            }
            "http-password" => self.http_password = Some(value),
            "http-user" => self.http_user = Some(value),
            "include-directories" => list(raw, &mut self.include),
            "input-file" => self.input = Some(value),
            "level" => self.level = Some(count()?),
            "limit-rate" => self.rate = bytes()?,
            "load-cookies" => self.load_cookies = Some(value),
            "max-redirect" => {
                self.redirects = Some(number(raw).ok_or_else(|| wrong("number", "."))?)
            }
            "method" => {
                let verb = raw.to_ascii_uppercase();
                if !bu_http::token(&verb) {
                    return Err(wrong("value", "."));
                }
                self.method = Some(verb)
            }
            "output-document" => self.output = Some(value),
            "output-file" => self.log = Some((value, false)),
            "password" => self.password = Some(value),
            "post-data" => self.post_data = Some(value),
            "post-file" => self.post_file = Some(value),
            "quota" => self.quota = bytes()?,
            "read-timeout" => self.read_timeout = Some(time()?),
            "referer" => self.referer = Some(value),
            "reject" => list(raw, &mut self.reject),
            "retry-on-http-error" => {
                for code in raw.split(|b| *b == b',') {
                    let code = number(code.trim_ascii()).ok_or_else(|| wrong("number", "."))?;
                    self.retry_codes.push(code)
                }
            }
            "save-cookies" => self.save_cookies = Some(value),
            "timeout" => {
                self.connect_timeout = Some(time()?);
                self.read_timeout = self.connect_timeout
            }
            "tries" => self.tries = Some(count()? as u64),
            "user" => self.user = Some(value),
            "user-agent" => self.agent = Some(value),
            "wait" => self.wait = Some(time()?),
            "waitretry" => self.retry_wait = Some(time()?),
            _ => return Err(invalid()),
        }
        Ok(())
    }
    pub fn login(&self, url: &Url) -> Result<Option<auth::Login>> {
        let (mut user, mut password) = (self.user.as_ref(), self.password.as_ref());
        if url.scheme != Scheme::Ftp {
            user = self.http_user.as_ref().or(user);
            password = self.http_password.as_ref().or(password);
        }
        auth::Login::new(url.login.as_deref(), user, password)
    }
    /// Options that GNU refuses together, with its messages.
    pub fn conflict(&self) -> Option<&'static str> {
        let post = self.post_data.is_some() || self.post_file.is_some();
        let body = self.body_data.is_some() || self.body_file.is_some();
        let single = self.single && self.input.is_none() && !self.walks();
        [
            (
                self.post_data.is_some() && self.post_file.is_some(),
                "You cannot specify both --post-data and --post-file.",
            ),
            (
                post && self.method.is_some(),
                "You cannot use --post-data or --post-file along with --method. \
                 --method expects data through --body-data and --body-file options",
            ),
            (
                body && self.method.is_none(),
                "You must specify a method through --method=HTTPMethod to use with \
                 --body-data or --body-file.",
            ),
            (
                self.body_data.is_some() && self.body_file.is_some(),
                "You cannot specify both --body-data and --body-file.",
            ),
            (
                self.no_clobber && self.timestamp && self.output.is_none(),
                "Can't timestamp and not clobber old files at the same time.",
            ),
            (
                self.convert && self.output.is_some() && !single,
                "Cannot specify both -k and -O if multiple URLs are given, or in \
                 combination\nwith -p or -r. See the manual for details.",
            ),
        ]
        .into_iter()
        .find_map(|(wrong, message)| wrong.then_some(message))
    }
    /// The verb and the body to send, if not a plain GET. A body file is read
    /// for each URL.
    pub fn body(&self) -> Result<Option<Submission<'_>>> {
        let data = self.body_data.as_ref().or(self.post_data.as_ref());
        let name = self.body_file.as_ref().or(self.post_file.as_ref());
        let body = match (data, name) {
            (Some(data), _) => Some(data.as_bytes().to_vec()),
            (None, Some(name)) => Some(std::fs::read(name).map_err(|e| {
                io::Error::other(BodyFile(format!(
                    "BODY data file {} missing: {}",
                    bu_quote::locale(name),
                    bu_inet::reason(&e)
                )))
            })?),
            (None, None) => None,
        };
        Ok(match &self.method {
            Some(verb) => Some((verb, body)),
            None => body.map(|body| (&b"POST"[..], Some(body))),
        })
    }

    /// Whether pages are read for links at all.
    pub fn walks(&self) -> bool {
        self.recursive || self.requisites
    }
    /// Whether -A or -R leaves out this file, which is then only read for its
    /// links. The listing of an FTP directory is not such a file.
    pub fn skims(&self, url: &Url) -> bool {
        let listing = url.scheme == Scheme::Ftp && url.path().ends_with(b"/");
        self.walks() && self.output.is_none() && !listing && !spider::wants(self, url)
    }
    /// Whether files go into directories named after the URL.
    pub fn tree(&self) -> bool {
        self.directories.unwrap_or(self.walks())
    }
    /// How often to try one file. Only a request for retries turns them on.
    pub fn attempts(&self) -> u64 {
        let asked = self.retry_wait.is_some() || !self.retry_codes.is_empty();
        match self.tries {
            Some(0) => u64::MAX,
            Some(tries) => tries,
            None if asked => 20,
            None => 1,
        }
    }
    pub fn say(&self, text: std::fmt::Arguments<'_>) {
        if !self.quiet {
            let _ = self
                .messages
                .writer()
                .write_all(format!("{text}\n").as_bytes());
        }
    }
    /// Open the file that -o or -a names.
    pub fn open_log(&mut self) -> Result<()> {
        if let Some((name, append)) = &self.log {
            if name == "-" {
                use std::os::fd::AsFd;
                let out = io::stdout().as_fd().try_clone_to_owned()?;
                self.messages = Messages(Some(out.into()));
                return Ok(());
            }
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(*append)
                .truncate(!append)
                .open(name)
                .map_err(|e| {
                    let name = bu_quote::locale(name);
                    io::Error::new(e.kind(), format!("{name}: {}", bu_inet::reason(&e)))
                })?;
            self.messages = Messages(Some(file));
        }
        Ok(())
    }

    pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Self, Vec<OsString>)> {
        let mut opt = Self::default();
        let mut urls = Vec::new();
        while let Some(arg) = args.next() {
            let raw = arg.as_bytes();
            let mut words = Vec::new();
            if raw == b"--" {
                urls.extend(args);
                break;
            } else if let Some(word) = raw.strip_prefix(b"--") {
                let (name, value) = split(word, b'=');
                let (name, _, takes) = long(name)?;
                let attached = word.contains(&b'=');
                if attached && !takes {
                    return Err(invalid());
                }
                words.push((*name, attached.then(|| OsStr::from_bytes(value).to_owned())));
            } else if raw.len() > 1 && raw.starts_with(b"-") {
                let mut flags = &raw[1..];
                while !flags.is_empty() {
                    let fits = |e: &&(&str, &str, bool)| {
                        !e.1.is_empty() && flags.starts_with(e.1.as_bytes())
                    };
                    let (name, short, takes) = TABLE.iter().find(fits).ok_or_else(invalid)?;
                    flags = &flags[short.len()..];
                    let value = takes.then(|| std::mem::take(&mut flags));
                    let value = value.filter(|v| !v.is_empty());
                    words.push((*name, value.map(|v| OsStr::from_bytes(v).to_owned())));
                }
            } else {
                urls.push(arg);
                continue;
            }
            for (name, value) in words {
                match name {
                    "version" => {
                        println!(
                            "{}",
                            bu_diag::version_line("wget", env!("CARGO_PKG_VERSION"))
                        );
                        return Ok((Self::default(), Vec::new()));
                    }
                    "help" => {
                        println!("{HELP}");
                        return Ok((Self::default(), Vec::new()));
                    }
                    _ if TABLE.iter().any(|e| e.0 == name && e.2) => {
                        let value = value.or_else(|| args.next()).ok_or_else(invalid)?;
                        opt.value(name, value)?
                    }
                    _ => opt.flag(name)?,
                }
            }
        }
        if urls.is_empty() && opt.input.is_none() {
            return Err(io::Error::other("missing URL"));
        }
        opt.single = urls.len() == 1;
        opt.recursive |= opt.mirror;
        opt.timestamp |= opt.mirror;
        if opt.output.is_some() {
            opt.timestamp = false
        }
        Ok((opt, urls))
    }
}
