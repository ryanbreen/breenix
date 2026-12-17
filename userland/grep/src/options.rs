use bu_bytes::ByteSlice;
use bu_color::When;
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::Path,
};

pub const TABLE: &[Spec] = &[
    Spec::new("extended-regexp", Some('E'), Flag),
    Spec::new("fixed-strings", Some('F'), Flag),
    Spec::new("basic-regexp", Some('G'), Flag),
    Spec::new("perl-regexp", Some('P'), Flag),
    Spec::new("regexp", Some('e'), Required),
    Spec::new("file", Some('f'), Required),
    Spec::new("ignore-case", Some('i'), Flag),
    Spec::new("y", Some('y'), Flag),
    Spec::new("no-ignore-case", None, Flag),
    Spec::new("invert-match", Some('v'), Flag),
    Spec::new("word-regexp", Some('w'), Flag),
    Spec::new("line-regexp", Some('x'), Flag),
    Spec::new("count", Some('c'), Flag),
    Spec::new("color", None, Optional),
    Spec::new("colour", None, Optional),
    Spec::new("files-without-match", Some('L'), Flag),
    Spec::new("files-with-matches", Some('l'), Flag),
    Spec::new("max-count", Some('m'), Required),
    Spec::new("only-matching", Some('o'), Flag),
    Spec::new("quiet", Some('q'), Flag),
    Spec::new("silent", None, Flag),
    Spec::new("no-messages", Some('s'), Flag),
    Spec::new("byte-offset", Some('b'), Flag),
    Spec::new("with-filename", Some('H'), Flag),
    Spec::new("no-filename", Some('h'), Flag),
    Spec::new("label", None, Required),
    Spec::new("line-number", Some('n'), Flag),
    Spec::new("initial-tab", Some('T'), Flag),
    Spec::new("null", Some('Z'), Flag),
    Spec::new("null-data", Some('z'), Flag),
    Spec::new("after-context", Some('A'), Required),
    Spec::new("before-context", Some('B'), Required),
    Spec::new("context", Some('C'), Required),
    Spec::new("group-separator", None, Required),
    Spec::new("no-group-separator", None, Flag),
    Spec::new("text", Some('a'), Flag),
    Spec::new("binary-files", None, Required),
    Spec::new("I", Some('I'), Flag),
    Spec::new("devices", Some('D'), Required),
    Spec::new("directories", Some('d'), Required),
    Spec::new("recursive", Some('r'), Flag),
    Spec::new("dereference-recursive", Some('R'), Flag),
    Spec::new("include", None, Required),
    Spec::new("exclude", None, Required),
    Spec::new("exclude-dir", None, Required),
    Spec::new("exclude-from", None, Required),
    Spec::new("line-buffered", None, Flag),
    Spec::new("binary", Some('U'), Flag),
    Spec::new("version", Some('V'), Flag),
    Spec::new("help", None, Flag),
];

pub const HELP: &str = r#"Usage: grep [OPTION]... PATTERNS [FILE]...
Search records from files or standard input (-). A match exits 0, no match
exits 1, and trouble exits 2. With -q a match takes priority over trouble.

  -G, -E, -F, -P    Basic (default), extended, literal or Perl patterns
  -e PATTERN        Add a pattern or newline-separated alternatives
  -f FILE           Add patterns from FILE, one per line
  -i, -y            Fold case (--no-ignore-case cancels)
  -v                Select records that fail to match
  -w, -x            Require word boundaries or a whole record
  -c                Print the selected count for each file
  -l, -L            List files with or without selected records
  -m NUM            Stop after NUM selections in each input
  -o                Print each nonempty match separately
  -q, -s            Stop silently on success, or suppress file errors
  -H, -h            Force or hide file names (--label=NAME names stdin)
  -n, -b, -T        Show record numbers, byte positions, align with a tab
  -Z, -z            End file names or input and output records with NUL
  -A N, -B N, -C N  Include N following, preceding or surrounding records
  --group-separator=TEXT, --no-group-separator   Set or omit context divider
  --color[=WHEN]    Use GREP_COLORS (always, never or auto)
  --line-buffered   Flush each output record
  -a, -I            Treat binary files as text or skip their matches
  --binary-files=TYPE   binary, text or without-match
  -U                Use native byte input
  -D ACTION         read or skip devices
  -d ACTION         read, skip or recurse into directories
  -r, -R            Descend, following operand links or all links
  --include=GLOB, --exclude=GLOB, --exclude-dir=GLOB   Filter names
  --exclude-from=FILE   Read exclusion patterns
  --help, -V        Show usage or release
"#;

#[derive(Default, PartialEq, Clone, Copy)]
pub enum Binary {
    #[default]
    Detect,
    Text,
    Skip,
}
#[derive(Default, PartialEq, Clone, Copy)]
pub enum Dirs {
    #[default]
    Read,
    Skip,
    Recurse,
}

#[derive(Default)]
pub struct Options {
    pub mode: char,
    pub patterns: Vec<Vec<u8>>,
    pub files: Vec<OsString>,
    pub fold: bool,
    pub invert: bool,
    pub word: bool,
    pub exact: bool,
    pub count: bool,
    pub list: Option<bool>,
    pub max: Option<usize>,
    pub only: bool,
    pub quiet: bool,
    pub silent: bool,
    pub byte: bool,
    pub filename: Option<bool>,
    pub label: OsString,
    pub number: bool,
    pub tab: bool,
    pub null: bool,
    pub delim: u8,
    pub before: usize,
    pub after: usize,
    pub context: bool,
    pub separator: Option<OsString>,
    pub color: bool,
    pub flush: bool,
    pub binary: Binary,
    pub devices: Option<bool>,
    pub dirs: Dirs,
    pub logical: bool,
    pub filters: Vec<(bool, OsString)>,
    pub excluded: Vec<OsString>,
    pub implicit: bool,
}

fn lines(file: &OsStr) -> Result<Vec<Vec<u8>>, ParseError> {
    let mut s = Vec::new();
    bu_io::input(file)
        .and_then(|mut f| f.read_to_end(&mut s))
        .map_err(|e| ParseError::File(file.to_owned(), e))?;
    Ok(s.split_inclusive(|&b| b == b'\n')
        .map(|p| p.strip_suffix(b"\n").unwrap_or(p).to_vec())
        .collect())
}

pub enum ParseError {
    File(OsString, std::io::Error),
    Usage,
    Trouble(String),
    Directory(OsString),
}

impl<T: Into<String>> From<T> for ParseError {
    fn from(message: T) -> Self {
        Self::Trouble(message.into())
    }
}

impl Options {
    pub fn accepts(&self, path: &Path, dir: bool, operand: bool) -> bool {
        let matches = |glob: &OsStr| {
            if operand {
                bu_walk::matches_path_suffix(glob, path)
            } else {
                bu_walk::matches(glob, path.file_name().unwrap_or_default())
            }
        };
        if dir {
            return !self.excluded.iter().any(|g| matches(g));
        }
        self.filters
            .iter()
            .rev()
            .find(|(_, g)| matches(g))
            .map_or_else(|| !self.filters.first().is_some_and(|p| p.0), |p| p.0)
    }

    pub fn parse(name: &str, args: &[OsString]) -> Result<Self, ParseError> {
        let mut o = Self {
            flush: std::io::IsTerminal::is_terminal(&std::io::stdout()),
            label: "(standard input)".into(),
            delim: b'\n',
            separator: Some("--".into()),
            mode: match name {
                "egrep" => 'E',
                "fgrep" => 'F',
                _ => '\0',
            },
            ..Self::default()
        };
        let parsed = bu_opt::getopt_long(TABLE, args).map_err(|e| {
            format!("{e}\nUsage: grep [OPTION]... PATTERNS [FILE]...\nTry 'grep --help' for more information.")
        })?;
        let mut supplied = false;
        let (mut before, mut after, mut both) = (None, None, 0);
        for opt in parsed.options {
            let raw = opt.value.unwrap_or_default();
            let v = raw.as_bytes();
            let decimal = |digits: &[u8]| {
                (!digits.is_empty() && digits.iter().all(u8::is_ascii_digit)).then(|| {
                    digits.iter().fold(0usize, |n, b| {
                        n.saturating_mul(10).saturating_add(usize::from(b - b'0'))
                    })
                })
            };
            let n = || {
                decimal(v.strip_prefix(b"+").unwrap_or(v)).ok_or_else(|| {
                    format!(
                        "{}: invalid context length argument",
                        raw.as_bytes().diagnostic()
                    )
                })
            };
            match opt.name {
                "extended-regexp" | "basic-regexp" | "fixed-strings" | "perl-regexp" => {
                    let m = match opt.name {
                        "extended-regexp" => 'E',
                        "fixed-strings" => 'F',
                        "perl-regexp" => 'P',
                        _ => 'G',
                    };
                    if o.mode != '\0' && o.mode != m {
                        return Err("conflicting matchers specified".into());
                    }
                    o.mode = m;
                }
                "regexp" => {
                    supplied = true;
                    o.patterns
                        .extend(raw.as_bytes().split(|&b| b == b'\n').map(<[u8]>::to_vec))
                }
                "file" => {
                    supplied = true;
                    o.patterns.extend(lines(raw)?)
                }
                "ignore-case" | "y" => o.fold = true,
                "no-ignore-case" => o.fold = false,
                "invert-match" => o.invert = true,
                "word-regexp" => o.word = true,
                "line-regexp" => o.exact = true,
                "count" => o.count = true,
                "files-without-match" => o.list = Some(false),
                "files-with-matches" => o.list = Some(true),
                "max-count" => {
                    o.max = if let Some(digits) = v.strip_prefix(b"-") {
                        decimal(digits).ok_or("invalid max count")?;
                        None
                    } else {
                        Some(
                            decimal(v.strip_prefix(b"+").unwrap_or(v))
                                .ok_or("invalid max count")?,
                        )
                    }
                }
                "only-matching" => o.only = true,
                "quiet" | "silent" => o.quiet = true,
                "no-messages" => o.silent = true,
                "byte-offset" => o.byte = true,
                "with-filename" => o.filename = Some(true),
                "no-filename" => o.filename = Some(false),
                "label" => o.label = raw.to_owned(),
                "line-number" => o.number = true,
                "initial-tab" => o.tab = true,
                "null" => o.null = true,
                "null-data" => o.delim = 0,
                "before-context" => before = Some(n()?),
                "after-context" => after = Some(n()?),
                "context" => {
                    both = n()?;
                    o.context = true
                }
                "group-separator" => o.separator = Some(raw.to_owned()),
                "no-group-separator" => o.separator = None,
                "color" | "colour" => {
                    o.color = match v {
                        b"yes" | b"force" => true,
                        b"no" | b"none" => false,
                        b"" | b"tty" | b"if-tty" => {
                            bu_sys::isatty_fd(1)
                                && std::env::var_os("TERM").is_some_and(|t| t != "dumb")
                        }
                        s => std::str::from_utf8(s)
                            .ok()
                            .and_then(When::parse)
                            .ok_or("invalid color argument")?
                            .enabled(
                                bu_sys::isatty_fd(1)
                                    && std::env::var_os("TERM").is_some_and(|s| s != "dumb"),
                            ),
                    }
                }
                "line-buffered" => o.flush = true,
                "text" => o.binary = Binary::Text,
                "I" => o.binary = Binary::Skip,
                "binary-files" => {
                    o.binary = match v {
                        b"binary" => Binary::Detect,
                        b"text" => Binary::Text,
                        b"without-match" => Binary::Skip,
                        _ => return Err("unknown binary-files type".into()),
                    }
                }
                "devices" => {
                    o.devices = Some(match v {
                        b"read" => true,
                        b"skip" => false,
                        _ => return Err("unknown devices method".into()),
                    })
                }
                "directories" => {
                    o.dirs = match v {
                        b"rea" | b"read" => Dirs::Read,
                        b"s" | b"sk" | b"ski" | b"skip" => Dirs::Skip,
                        b"rec" | b"recu" | b"recur" | b"recurs" | b"recurse" => Dirs::Recurse,
                        _ => return Err(ParseError::Directory(raw.to_owned())),
                    }
                }
                "recursive" | "dereference-recursive" => {
                    o.dirs = Dirs::Recurse;
                    o.logical = opt.name == "dereference-recursive"
                }
                "include" | "exclude" => o.filters.push((opt.name == "include", raw.to_owned())),
                "exclude-from" => o.filters.extend(
                    lines(raw)?
                        .into_iter()
                        .map(|g| (false, OsString::from_vec(g))),
                ),
                "exclude-dir" => {
                    let mut bytes = raw.as_bytes();
                    while let Some(rest) = bytes.strip_suffix(b"/") {
                        bytes = rest;
                    }
                    o.excluded.push(OsStr::from_bytes(bytes).to_owned());
                }
                "binary" => {} // Native streams have no CRLF translation.
                "version" | "help" => {
                    o.mode = if opt.name == "version" { 'V' } else { '?' };
                    return Ok(o);
                }
                _ => unreachable!(),
            }
        }
        o.context |= before.is_some() || after.is_some();
        o.before = before.unwrap_or(both);
        o.after = after.unwrap_or(both);
        let mut files = parsed.operands.into_iter().map(OsStr::to_owned);
        if !supplied {
            let p = files.next().ok_or(ParseError::Usage)?;
            o.patterns
                .extend(p.as_bytes().split(|&b| b == b'\n').map(<[u8]>::to_vec));
        }
        o.files = files.collect();
        if o.files.is_empty() {
            o.implicit = o.dirs == Dirs::Recurse;
            o.files.push(if o.implicit { "." } else { "-" }.into())
        }
        Ok(o)
    }
}

// Translate the historical -NUM spelling only in option position.
pub fn arguments() -> Vec<OsString> {
    let mut args = Vec::new();
    let mut words = std::env::args_os().skip(1);
    let mut value = false;
    while let Some(arg) = words.next() {
        let bytes = arg.as_bytes();
        if value {
            value = false;
        } else if arg == "--"
            || (!bytes.starts_with(b"-") || arg == "-")
                && std::env::var_os("POSIXLY_CORRECT").is_some()
        {
            args.push(arg);
            args.extend(words);
            break;
        } else if let Some(long) = bytes.strip_prefix(b"--") {
            let key = long.split(|&b| b == b'=').next().unwrap();
            if matches!(key, b"col" | b"colo") {
                let mut canonical = OsString::from("--color");
                canonical.push(OsStr::from_bytes(&long[key.len()..]));
                args.push(canonical);
                continue;
            }
            value = matches!(
                long,
                b"regexp"
                    | b"file"
                    | b"label"
                    | b"include"
                    | b"exclude"
                    | b"exclude-dir"
                    | b"exclude-from"
                    | b"group-separator"
                    | b"devices"
                    | b"directories"
                    | b"binary-files"
                    | b"max-count"
                    | b"after-context"
                    | b"before-context"
                    | b"context"
            );
        } else if let Some(short) = bytes.strip_prefix(b"-") {
            // A value-taking option owns the entire remainder, including digits.
            let mut flags = OsString::from("-");
            let mut i = 0;
            while i < short.len() {
                if b"efmABCDd".contains(&short[i]) {
                    value = i + 1 == short.len();
                    flags.push(OsStr::from_bytes(&short[i..]));
                    break;
                }
                if short[i].is_ascii_digit() {
                    let start = i;
                    while i < short.len() && short[i].is_ascii_digit() {
                        i += 1;
                    }
                    let mut context = OsString::from("-C");
                    context.push(OsStr::from_bytes(&short[start..i]));
                    args.push(context);
                } else {
                    flags.push(OsStr::from_bytes(&short[i..i + 1]));
                    i += 1;
                }
            }
            if flags != "-" || short.is_empty() {
                args.push(flags);
            }
            continue;
        }
        args.push(arg);
    }
    args
}
