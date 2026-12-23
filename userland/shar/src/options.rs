//! shar's command line, and the file list that can take its place.
use crate::{
    member::{Compactor, Encoding, Storage},
    script::{Existing, Limit, Style},
};
use bu_opt::{Arg, OptionValue, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub const HELP: &str = "Usage: shar [OPTION]... FILE...
Write a shell script that makes each FILE again when sh or unshar runs it.
A directory stands for the files in it. Without FILE, read the names from
standard input, one on each line.

Compression:
  -p, --intermix-type       let the options that choose a compressor, a level,
                            or an encoding also come between files
  -C, --compactor=PROGRAM   compress with gzip, bzip2, xz, or none
  -z, --gzip                the same as -C gzip
  -j, --bzip2               the same as -C bzip2
  -g, --level-of-compression=N  compress at level N, from 1 to 9 (default 9)
Encoding:
  -M, --mixed-uuencode      uuencode the files that are not text (default)
  -B, --uuencode            uuencode every file
  -T, --text-files          store every file as text
Input and output:
  -o, --output-prefix=NAME  write to NAME.01 and so on, or to names that a
                            printf(1) format such as part%03d gives
  -l, --whole-size-limit=N  start another output file before N kilobytes
  -L, --split-size-limit=N  the same, and split files where it helps
  -I, --input-file-list=FILE  read the names of files from FILE
  -S, --stdin-file-list     read them from standard input
Headers:
  -n, --archive-name=NAME   name the archive
  -s, --submitter=ADDRESS   name the sender
  -a, --net-headers         start with Submitted-by and Archive-name lines
  -c, --cut-mark            start with a line that says to cut there
  -t, --translate           accepted; the script's messages are English
The script:
      --no-character-count  do not check sizes
  -D, --no-md5-digest       do not check MD5 digests
  -F, --force-prefix        put an X before every line of text
  -d, --here-delimiter=WORD  end each file with WORD (default SHAR_EOF)
  -V, --vanilla-operation   use only echo, test, sed, and mkdir
  -P, --no-piping           use temporary files and no pipes
  -x, --no-check-existing   overwrite existing files
  -X, --query-user          ask before overwriting a file
  -m, --no-timestamp        do not restore modification times
  -Q, --quiet-unshar        unpack without messages
  -f, --basename            store files without their directories
      --no-i18n             accepted; the script's messages are English
Information:
      --print-text-domain-dir  print the directory of message catalogs
  -q, --quiet, --silent     do not list the files
  -h, --help                show this help
  -v, --version             show the version
";

const OPTIONS: &[Spec] = &[
    Spec::new("intermix-type", Some('p'), Arg::Flag),
    Spec::new("compactor", Some('C'), Arg::Required),
    Spec::new("gzip", Some('z'), Arg::Flag),
    Spec::new("bzip2", Some('j'), Arg::Flag),
    Spec::new("level-of-compression", Some('g'), Arg::Required),
    Spec::new("level-for-gzip", None, Arg::Required),
    Spec::new("mixed-uuencode", Some('M'), Arg::Flag),
    Spec::new("uuencode", Some('B'), Arg::Flag),
    Spec::new("text-files", Some('T'), Arg::Flag),
    Spec::new("output-prefix", Some('o'), Arg::Required),
    Spec::new("whole-size-limit", Some('l'), Arg::Required),
    Spec::new("split-size-limit", Some('L'), Arg::Required),
    Spec::new("input-file-list", Some('I'), Arg::Required),
    Spec::new("stdin-file-list", Some('S'), Arg::Flag),
    Spec::new("archive-name", Some('n'), Arg::Required),
    Spec::new("submitter", Some('s'), Arg::Required),
    Spec::new("net-headers", Some('a'), Arg::Flag),
    Spec::new("cut-mark", Some('c'), Arg::Flag),
    Spec::new("translate", Some('t'), Arg::Flag),
    Spec::new("no-character-count", None, Arg::Flag),
    Spec::new("no-md5-digest", Some('D'), Arg::Flag),
    Spec::new("force-prefix", Some('F'), Arg::Flag),
    Spec::new("here-delimiter", Some('d'), Arg::Required),
    Spec::new("vanilla-operation", Some('V'), Arg::Flag),
    Spec::new("no-piping", Some('P'), Arg::Flag),
    Spec::new("no-check-existing", Some('x'), Arg::Flag),
    Spec::new("query-user", Some('X'), Arg::Flag),
    Spec::new("no-timestamp", Some('m'), Arg::Flag),
    Spec::new("quiet-unshar", Some('Q'), Arg::Flag),
    Spec::new("basename", Some('f'), Arg::Flag),
    Spec::new("no-i18n", None, Arg::Flag),
    Spec::new("print-text-domain-dir", None, Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

/// The options that -p allows among the files.
const INTERMIXED: &[Spec] = &[
    Spec::new("compactor", Some('C'), Arg::Required),
    Spec::new("gzip", Some('z'), Arg::Flag),
    Spec::new("bzip2", Some('j'), Arg::Flag),
    Spec::new("level-of-compression", Some('g'), Arg::Required),
    Spec::new("level-for-gzip", None, Arg::Required),
    Spec::new("mixed-uuencode", Some('M'), Arg::Flag),
    Spec::new("uuencode", Some('B'), Arg::Flag),
    Spec::new("text-files", Some('T'), Arg::Flag),
];

pub enum Information {
    Help,
    Version,
    Catalogs,
}

/// Where the names of the files come from.
pub enum Files {
    /// The command line, each with the storage in force there.
    Named(Vec<(OsString, Storage)>),
    /// A file, or standard input.
    Listed(Option<OsString>),
}

pub struct Command {
    pub style: Style,
    pub storage: Storage,
    pub intermixed: bool,
    pub files: Files,
    pub output: Option<Pattern>,
    pub limit: Option<Limit>,
    pub delimiter: Vec<u8>,
    pub prefix: bool,
    pub base_names: bool,
    pub quiet: bool,
}

pub enum Request {
    Tell(Information),
    Write(Box<Command>),
}

/// A usage error. The reference has two statuses for them.
pub struct Fault(pub OsString, pub u8);

const OPTION: u8 = 1;
const USAGE: u8 = 64;

fn option(message: impl Into<OsString>) -> Fault {
    Fault(message.into(), OPTION)
}

fn named(prefix: &str, value: &OsStr, suffix: &str) -> OsString {
    let mut out = OsString::from(prefix);
    out.push(value);
    out.push(suffix);
    out
}

/// The options before each file that say how it is stored. False for any
/// other option.
fn store(storage: &mut Storage, given: &OptionValue) -> Result<bool, Fault> {
    match (given.name, given.value) {
        ("mixed-uuencode", _) => storage.encoding = Encoding::Mixed,
        ("uuencode", _) => storage.encoding = Encoding::Binary,
        ("text-files", _) => storage.encoding = Encoding::Text,
        ("gzip", _) => storage.compactor = Some(Compactor::Gzip),
        ("bzip2", _) => storage.compactor = Some(Compactor::Bzip2),
        ("compactor", Some(name)) if name == "none" => storage.compactor = None,
        ("compactor", Some(name)) => {
            let known = Compactor::ALL.into_iter().find(|c| name == c.name());
            storage.compactor = Some(known.ok_or_else(|| {
                option(named(
                    "unknown compactor '",
                    name,
                    "' (use gzip, bzip2, xz, or none)",
                ))
            })?);
        }
        ("level-of-compression" | "level-for-gzip", Some(level)) => {
            storage.level = match level.as_bytes() {
                [digit @ b'1'..=b'9'] => digit - b'0',
                _ => {
                    let suffix = "' is not from 1 to 9";
                    return Err(option(named("compression level '", level, suffix)));
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// shar(1), --whole-size-limit: a number below 1024 counts kilobytes, and a
/// suffix multiplies it.
fn size(value: &OsStr) -> Result<usize, Fault> {
    let text = value.as_bytes();
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    let number = std::str::from_utf8(&text[..digits])
        .ok()
        .and_then(|s| s.parse::<usize>().ok());
    let unit = match &text[digits..] {
        b"" => 1,
        b"k" => 1000,
        b"K" => 1 << 10,
        b"m" => 1_000_000,
        b"M" => 1 << 20,
        _ => 0,
    };
    let bytes = number.and_then(|n| n.checked_mul(unit)).map(|n| match n {
        8..=1023 => n * 1024,
        n => n,
    });
    bytes
        .filter(|n| (8192..=4_194_304).contains(n))
        .ok_or_else(|| option(named("size limit '", value, "' is not from 8K to 4M")))
}

/// Read the options, and how the files are named.
pub fn parse(args: &[OsString]) -> Result<Request, Fault> {
    let parsed = bu_opt::parse_native(OPTIONS, args, true, |_| false).map_err(option)?;
    let mut storage = Storage {
        encoding: Encoding::Mixed,
        compactor: None,
        level: 9,
    };
    let mut style = Style::default();
    let mut output = None;
    let mut limit = None;
    let mut list = None;
    let mut submitter = None;
    let mut net_headers = false;
    let mut intermixed = false;
    let mut base_names = false;
    let mut quiet = false;
    let mut prefix = false;
    let mut delimiter = b"SHAR_EOF".to_vec();
    let mut encodings = 0;
    let mut quiets = 0;
    for given in &parsed.options {
        if store(&mut storage, given)? {
            encodings += usize::from(matches!(
                given.name,
                "mixed-uuencode" | "uuencode" | "text-files"
            ));
            continue;
        }
        let value = given.value.unwrap_or_default();
        match given.name {
            "help" => return Ok(Request::Tell(Information::Help)),
            "version" => return Ok(Request::Tell(Information::Version)),
            "print-text-domain-dir" => return Ok(Request::Tell(Information::Catalogs)),
            "intermix-type" => intermixed = true,
            "output-prefix" => output = Some(Pattern::new(value.as_bytes())?),
            "whole-size-limit" | "split-size-limit" if limit.is_some() => {
                return Err(option("only one size limit option is allowed"));
            }
            "whole-size-limit" => limit = Some(Limit::Whole(size(value)?)),
            "split-size-limit" => limit = Some(Limit::Split(size(value)?)),
            "input-file-list" => list = Some((value != "-").then(|| value.to_os_string())),
            "stdin-file-list" => list = Some(None),
            "archive-name" => style.name = Some(value.as_bytes().to_vec()),
            "submitter" => submitter = Some(value.as_bytes().to_vec()),
            "net-headers" => net_headers = true,
            "cut-mark" => style.cut_mark = true,
            "no-character-count" => style.no_count = true,
            "no-md5-digest" => style.no_digest = true,
            "force-prefix" => prefix = true,
            "here-delimiter" => {
                if value.is_empty() || value.as_bytes().contains(&b'\n') {
                    return Err(option("the delimiter must be one line with text"));
                }
                delimiter = value.as_bytes().to_vec();
            }
            "vanilla-operation" => style.vanilla = true,
            "no-piping" => style.no_pipes = true,
            "no-check-existing" => style.existing = Existing::Overwrite,
            // With both, the reference's script asks.
            "query-user" => style.existing = Existing::Ask,
            "no-timestamp" => style.no_times = true,
            "quiet-unshar" => style.silent = true,
            "basename" => base_names = true,
            "quiet" | "silent" => {
                quiet = true;
                quiets += 1;
            }
            // The script's messages are in English only.
            _ => {}
        }
    }
    let has = |name: &str| parsed.options.iter().any(|given| given.name == name);
    if style.vanilla {
        for name in ["compactor", "gzip", "bzip2", "intermix-type", "query-user"] {
            if has(name) {
                let message = format!("the '{name}' and 'vanilla-operation' options conflict");
                return Err(option(message));
            }
        }
        // The others need uudecode.
        storage.encoding = Encoding::Text;
    }
    if has("query-user") {
        style.existing = Existing::Ask;
    }
    if encodings > 1 {
        return Err(option("only one of -M, -B, and -T is allowed"));
    }
    if quiets > 1 {
        return Err(option("only one quiet option is allowed"));
    }
    if limit.is_some() && output.is_none() {
        return Err(option("a size limit requires the 'output-prefix' option"));
    }
    if net_headers {
        if style.name.is_none() {
            return Err(option("'net-headers' requires the 'archive-name' option"));
        }
        style.submitter = Some(submitter.unwrap_or_default());
    }
    let files = named_files(&parsed, args, storage, intermixed)?;
    let files = match list {
        Some(_) if !files.is_empty() => {
            return Err(Fault(
                "files are named both here and in a list".into(),
                USAGE,
            ));
        }
        Some(list) => Files::Listed(list),
        None if files.is_empty() => Files::Listed(None),
        None => Files::Named(files),
    };
    Ok(Request::Write(Box::new(Command {
        style,
        storage,
        intermixed,
        files,
        output,
        limit,
        delimiter,
        prefix,
        base_names,
        quiet,
    })))
}

/// The operands. The words from the first on are files, or, with -p, also the
/// options that change how the files after them are stored.
fn named_files(
    parsed: &Parsed,
    args: &[OsString],
    mut storage: Storage,
    intermixed: bool,
) -> Result<Vec<(OsString, Storage)>, Fault> {
    let mut rest = &args[args.len() - parsed.operands.len()..];
    if !intermixed {
        return Ok(rest.iter().map(|name| (name.clone(), storage)).collect());
    }
    let mut files = Vec::new();
    while !rest.is_empty() {
        let next = bu_opt::parse_native(INTERMIXED, rest, true, |_| false).map_err(option)?;
        for given in &next.options {
            store(&mut storage, given)?;
        }
        let Some((name, after)) = next.operands.split_first() else {
            break;
        };
        files.push((name.to_os_string(), storage));
        rest = &rest[rest.len() - after.len()..];
    }
    Ok(files)
}

/// The names in a list, one on each line. With -p, a line that starts with a
/// hyphen is an option, and its value may follow it.
pub fn listed(text: &[u8], command: &Command) -> Result<Vec<(OsString, Storage)>, Fault> {
    let mut storage = command.storage;
    let mut files = Vec::new();
    for line in text.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        if command.intermixed && line.starts_with(b"-") {
            let words: Vec<_> = line
                .splitn(2, |b| b.is_ascii_whitespace())
                .map(|word| OsString::from_vec(word.trim_ascii().to_vec()))
                .filter(|word| !word.is_empty())
                .collect();
            let given = bu_opt::parse_native(INTERMIXED, &words, true, |_| false);
            let given = given.map_err(option)?;
            if let Some(word) = given.operands.first() {
                return Err(option(named(
                    "unexpected '",
                    word,
                    "' in the list of files",
                )));
            }
            for given in &given.options {
                store(&mut storage, given)?;
            }
            continue;
        }
        files.push((OsStr::from_bytes(line).to_os_string(), storage));
    }
    Ok(files)
}

/// The names of the output files: a printf(3) format with one integer.
pub struct Pattern {
    before: Vec<u8>,
    left: bool,
    zeros: bool,
    width: usize,
    digits: usize,
    radix: u8,
    after: Vec<u8>,
}

impl Pattern {
    fn new(text: &[u8]) -> Result<Self, Fault> {
        let wrong = |reason| {
            let suffix = format!("' {reason}");
            Fault(
                named("output name '", OsStr::from_bytes(text), &suffix),
                USAGE,
            )
        };
        let mut out = Self {
            before: Vec::new(),
            left: false,
            zeros: false,
            width: 0,
            digits: 2,
            radix: b'd',
            after: Vec::new(),
        };
        let mut found = false;
        let mut rest = text;
        while let Some((&first, after)) = rest.split_first() {
            rest = after;
            if first == b'%' {
                if rest.first() != Some(&b'%') {
                    if found {
                        return Err(wrong("has more than one number"));
                    }
                    found = true;
                    rest = out
                        .conversion(rest)
                        .ok_or_else(|| wrong("is not a usable format"))?;
                    continue;
                }
                rest = &rest[1..];
            }
            if found {
                &mut out.after
            } else {
                &mut out.before
            }
            .push(first);
        }
        if !found {
            out.before.push(b'.');
        }
        Ok(out)
    }

    /// Read what follows a percent sign, up to its letter.
    fn conversion<'t>(&mut self, mut text: &'t [u8]) -> Option<&'t [u8]> {
        self.digits = 1;
        while let Some(flag @ (b'0' | b'-')) = text.first() {
            self.zeros |= *flag == b'0';
            self.left |= *flag == b'-';
            text = &text[1..];
        }
        let number = |text: &mut &'t [u8]| {
            let n = text.iter().take_while(|b| b.is_ascii_digit()).count();
            let value = std::str::from_utf8(&text[..n]).ok()?;
            *text = &text[n..];
            // No file name is longer.
            let value = if n == 0 { 0 } else { value.parse().ok()? };
            (value <= 255).then_some(value)
        };
        self.width = number(&mut text)?;
        if let Some(rest) = text.strip_prefix(b".") {
            text = rest;
            self.digits = number(&mut text)?;
            self.zeros = false;
        }
        let (&letter, rest) = text.split_first()?;
        self.radix = match letter {
            b'd' | b'i' | b'u' => b'd',
            b'o' | b'x' | b'X' => letter,
            _ => return None,
        };
        Some(rest)
    }

    pub fn name(&self, number: usize) -> OsString {
        let digits = match self.radix {
            b'o' => format!("{number:o}"),
            b'x' => format!("{number:x}"),
            b'X' => format!("{number:X}"),
            _ => number.to_string(),
        };
        let digits = format!("{digits:0>width$}", width = self.digits);
        let width = self.width;
        let field = match (self.left, self.zeros) {
            (true, _) => format!("{digits:<width$}"),
            (false, true) => format!("{digits:0>width$}"),
            (false, false) => format!("{digits:>width$}"),
        };
        OsString::from_vec([&self.before[..], field.as_bytes(), &self.after].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names() {
        for (text, first, twelfth) in [
            ("p", "p.01", "p.12"),
            ("p%03d", "p001", "p012"),
            ("p%d.shar", "p1.shar", "p12.shar"),
            ("p%%d", "p%d.01", "p%d.12"),
            ("%2x-%%", " 1-%", " c-%"),
            ("p%-3d|", "p1  |", "p12 |"),
            ("p%5.3i", "p  001", "p  012"),
        ] {
            let Ok(pattern) = Pattern::new(text.as_bytes()) else {
                panic!("{text}");
            };
            assert_eq!(pattern.name(1), first, "{text}");
            assert_eq!(pattern.name(12), twelfth, "{text}");
        }
        for text in ["p%s", "p%d%d", "p%", "p%5", "p%n", "p%*d", "p%999999d"] {
            assert!(Pattern::new(text.as_bytes()).is_err(), "{text}");
        }
    }

    #[test]
    fn size_limits() {
        for (text, bytes) in [
            ("8", 8192),
            ("1023", 1023 * 1024),
            ("8192", 8192),
            ("10k", 10_000),
            ("8K", 8192),
            ("1m", 1_000_000),
            ("4M", 4_194_304),
        ] {
            assert!(size(text.as_ref()).is_ok_and(|n| n == bytes), "{text}");
        }
        for text in [
            "",
            "7",
            "8k",
            "1024",
            "5M",
            "4194305",
            "x",
            "9x",
            "99999999999999999999K",
        ] {
            assert!(size(text.as_ref()).is_err(), "{text}");
        }
    }
}
