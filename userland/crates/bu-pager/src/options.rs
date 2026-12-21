//! less(1) 668 OPTIONS. Keep path, prompt and search arguments as bytes.
use super::{keys::Bindings, Mode};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

#[derive(Default, Clone, Copy)]
pub(crate) enum Amount {
    #[default]
    Default,
    Fixed(isize),
    Fraction(f64),
}
impl Amount {
    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let s = std::str::from_utf8(bytes).map_err(|_| bad())?;
        if bytes.starts_with(b".") && bytes[1..].iter().all(u8::is_ascii_digit) {
            Ok(Self::Fraction(s.parse().map_err(|_| bad())?))
        } else {
            Ok(Self::Fixed(s.parse().map_err(|_| bad())?))
        }
    }
    pub fn size(self, span: usize, default: usize) -> usize {
        match self {
            Self::Default | Self::Fixed(0) => default,
            Self::Fixed(n) if n < 0 => span.saturating_sub(n.unsigned_abs()),
            Self::Fixed(n) => n as usize,
            Self::Fraction(f) => (span as f64 * f) as usize,
        }
    }
}
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Processing {
    #[default]
    Normal,
    Raw,
    Control,
}

#[derive(Default)]
pub(crate) struct Options {
    pub more: bool,
    pub color: bool,
    pub chop: bool,
    pub number: bool,
    pub quit: bool,
    pub primary: bool,
    pub smart: bool,
    pub end: bool,
    pub follow: bool,
    pub hint: bool,
    pub no_pause: bool,
    pub logical: bool,
    pub clear: bool,
    pub over: bool,
    pub squeeze: bool,
    pub lines: Option<usize>,
    pub start: usize,
    pub pattern: Option<Vec<u8>>,
    pub files: Vec<OsString>,
    pub all_files: bool,
    pub initial: Vec<u8>,
    pub skip_screen: bool,
    pub skip_target: bool,
    pub ignore: bool,
    pub jump: Amount,
    pub window: Amount,
    pub shift: Amount,
    pub match_shift: Amount,
    pub one_match: bool,
    pub no_highlight: bool,
    pub incremental: bool,
    pub modifiers: Vec<u8>,
    pub no_duplicates: bool,
    pub no_open: bool,
    pub force: bool,
    pub dumb: bool,
    pub quit_eof: bool,
    pub quit_again: bool,
    pub quit_intr: bool,
    pub intr: u8,
    pub follow_name: bool,
    pub close: bool,
    pub buffers: usize,
    pub bounded: bool,
    pub quiet: bool,
    pub silent: bool,
    pub no_vbell: bool,
    pub no_keypad: bool,
    pub back_limit: Option<usize>,
    pub forward_limit: Option<usize>,
    pub redraw: bool,
    pub style: u8,
    pub prompts: BTreeMap<u8, Vec<u8>>,
    pub no_lines: bool,
    pub file_size: bool,
    pub status: bool,
    pub status_width: usize,
    pub number_width: usize,
    pub status_line: bool,
    pub unread: bool,
    pub any_unread: bool,
    pub use_color: bool,
    pub colors: BTreeMap<u8, Vec<u8>>,
    pub blank: bool,
    pub raw: bool,
    pub special: Processing,
    pub bs: Option<Processing>,
    pub cr: Option<Processing>,
    pub tab: Option<Processing>,
    pub tabs: Vec<usize>,
    pub modelines: usize,
    pub marker: Vec<u8>,
    pub wrap: bool,
    pub header: usize,
    pub columns: usize,
    pub header_start: usize,
    pub unnumbered: bool,
    pub skip_lines: bool,
    pub skip_columns: bool,
    pub tag: Option<Vec<u8>>,
    pub tags: OsString,
    pub quotes: (u8, u8),
    pub keys: Bindings,
    pub secure: bool,
    backslash: bool,
}

pub const LESS: &str = "Usage: less [OPTIONS] [+COMMAND] [FILE ...]
Space moves forward, b moves back, g and G jump to the ends, q quits.
Search with / or ?, repeat with n or N, switch files with :n and :p.
  -m -M -P FORM   show progress or choose a prompt
  -N -J -s -~     numbers, status, squeeze blank lines, hide tildes
  -S -# N -x N    clip, shift by N cells, choose tab stops
  -R -r -u -U     show colors, raw bytes, overstrikes or controls
  -F -X -e -E -K  leave on short input, skip init, quit at EOF or interrupt
  -i -I -a -A     smart or full case folding, skip page or target
  -g -G -p RE -j N  first or no highlight, initial search, target row
  -t TAG -T PATH  jump to a tag or select its index
  +G +F +N        start at end, follow input, or go to line N
  --lesskey-src=PATH    load text key bindings
  --header=L,C,N        pin L rows and C columns starting on line N
  --wordwrap            prefer breaks between words
  --incsearch           show matches as you type";
const MORE: &str = "Usage: more [OPTIONS] [+LINE|+/PATTERN] [FILE ...]
Read a page at a time. Press Space for a page, Enter for a line or q to quit.
  -n N, -N  set page length   -s  collapse blank lines
  -l  ignore page breaks      -f  count unwrapped lines
  -d  show key hints          -e  leave at end of input
  -p  clear between pages     -c  overwrite from the top
  -u  accepted for compatibility";

fn positive(value: &[u8]) -> io::Result<usize> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| io::Error::other("expected a positive line count"))
}

/// An argument error in the argument's own bytes. `hint` adds getopt's
/// "Try 'more --help'" line, which util-linux more prints for option errors.
#[derive(Debug)]
pub(crate) struct Usage {
    pub text: Vec<u8>,
    pub hint: bool,
}
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use bu_bytes::ByteSlice;
        write!(f, "{}", self.text.diagnostic())
    }
}
impl std::error::Error for Usage {}
fn usage(pieces: &[&[u8]], hint: bool) -> io::Error {
    io::Error::other(Usage {
        text: pieces.concat(),
        hint,
    })
}
/// more's page length: util-linux reports the value it could not read.
fn more_count(value: &[u8]) -> io::Result<usize> {
    positive(value).map_err(|_| usage(&[b"argument error: '", value, b"'"], false))
}

fn bad() -> io::Error {
    io::Error::other("invalid option argument")
}
fn number(b: &[u8]) -> io::Result<usize> {
    std::str::from_utf8(b)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(bad)
}
pub fn tabs(b: &[u8]) -> io::Result<Vec<usize>> {
    let mut stops = Vec::new();
    for part in b.split(|&c| c == b',') {
        let n = number(part)?;
        if n <= stops.last().copied().unwrap_or(0) {
            return Err(bad());
        }
        stops.push(n)
    }
    Ok(stops)
}

fn short(name: &[u8]) -> Option<u8> {
    Some(match name {
        b"search-skip-screen" => b'a',
        b"SEARCH-SKIP-SCREEN" => b'A',
        b"buffers" => b'b',
        b"auto-buffers" => b'B',
        b"clear-screen" => b'c',
        b"CLEAR-SCREEN" => b'C',
        b"dumb" => b'd',
        b"color" => b'D',
        b"quit-at-eof" => b'e',
        b"QUIT-AT-EOF" => b'E',
        b"force" => b'f',
        b"quit-if-one-screen" => b'F',
        b"hilite-search" => b'g',
        b"HILITE-SEARCH" => b'G',
        b"max-back-scroll" => b'h',
        b"ignore-case" => b'i',
        b"IGNORE-CASE" => b'I',
        b"jump-target" => b'j',
        b"status-column" => b'J',
        b"lesskey-file" | b"lesskey" => b'k',
        b"quit-on-intr" => b'K',
        b"no-lessopen" => b'L',
        b"long-prompt" => b'm',
        b"LONG-PROMPT" => b'M',
        b"line-numbers" => b'n',
        b"LINE-NUMBERS" => b'N',
        b"pattern" => b'p',
        b"prompt" => b'P',
        b"quiet" | b"silent" => b'q',
        b"QUIET" | b"SILENT" => b'Q',
        b"raw-control-chars" => b'r',
        b"RAW-CONTROL-CHARS" => b'R',
        b"squeeze-blank-lines" => b's',
        b"chop-long-lines" => b'S',
        b"tag" => b't',
        b"tag-file" => b'T',
        b"underline-special" => b'u',
        b"UNDERLINE-SPECIAL" => b'U',
        b"hilite-unread" => b'w',
        b"HILITE-UNREAD" => b'W',
        b"tabs" => b'x',
        b"no-init" => b'X',
        b"max-forw-scroll" => b'y',
        b"window" => b'z',
        b"quotes" => b'"',
        b"tilde" => b'~',
        b"shift" => b'#',
        _ => return None,
    })
}

// In LESS a string argument runs to an unquoted '$' or the end of
// the variable. Only the next option starts a new argv-like word.
fn defaults(mut rest: &[u8], more: bool) -> impl Iterator<Item = OsString> + '_ {
    let mut backslash = false;
    std::iter::from_fn(move || {
        rest = rest.trim_ascii_start();
        if !more {
            while let Some(tail) = rest.strip_prefix(b"$") {
                rest = tail.trim_ascii_start();
            }
        }
        if rest.is_empty() {
            return None;
        }
        let word = rest.split(u8::is_ascii_whitespace).next()?;
        let mut end = word.len();
        if !more && !word.starts_with(b"+") {
            let strings = b"DjpPtTx\"#";
            let string = if let Some(long) = word.strip_prefix(b"--") {
                let name = long.split(|&c| c == b'=').next()?;
                backslash |= name == b"use-backslash";
                short(name).is_some_and(|c| strings.contains(&c))
                    || matches!(name, b"lesskey-content" | b"lesskey-src" | b"rscroll")
            } else {
                word.iter().any(|c| strings.contains(c))
            };
            if string {
                let mut quoted = false;
                end = rest
                    .iter()
                    .position(|&c| {
                        let stop = c == b'$' && !quoted;
                        quoted = backslash && !quoted && c == b'\\';
                        stop
                    })
                    .unwrap_or(rest.len());
            }
        }
        let (arg, tail) = rest.split_at(end);
        rest = tail;
        Some(if !more && !matches!(arg[0], b'-' | b'+') {
            OsString::from_vec([b"-".as_slice(), arg].concat())
        } else {
            OsString::from_vec(arg.to_vec())
        })
    })
}

impl Options {
    pub fn parse(
        mode: Mode,
        version: &str,
        argv: impl Iterator<Item = OsString>,
    ) -> io::Result<Option<Self>> {
        let more = mode == Mode::More;
        // Defaults from less(1) -b, -x, -P, -T, --intr, --rscroll and field widths.
        let mut opt = Self {
            more,
            primary: more,
            quit: more && env::var_os("POSIXLY_CORRECT").is_none(),
            buffers: 64 * 1024,
            intr: 24,
            number_width: 7,
            status_width: 2,
            tabs: vec![8],
            style: b's',
            tags: "tags".into(),
            quotes: (b'"', b'"'),
            marker: vec![b'>'],
            secure: env::var_os("LESSSECURE").is_some_and(|s| !s.is_empty()),
            ..Self::default()
        };
        if !more && !opt.secure {
            if let Some(home) = env::var_os("HOME").filter(|s| !s.is_empty()) {
                let path = std::path::PathBuf::from(home).join(".less");
                if path.is_file() {
                    if let Ok(text) = std::fs::read(path).and_then(|b| lesskey::decode(&b)) {
                        let mut keys = Bindings::default();
                        if keys.load(&text, false).is_ok() {
                            opt.keys = keys;
                        }
                    }
                }
            }
        }
        let env_args = env::var_os(if more { "MORE" } else { "LESS" }).unwrap_or_default();
        let mut args = defaults(env_args.as_bytes(), more).chain(argv.skip(1));
        while let Some(arg) = args.next() {
            match arg.as_bytes() {
                b"--" => {
                    opt.files.extend(args);
                    break;
                }
                b"--help" | b"-?" if !more => {
                    bu_diag::stdout(|out| writeln!(out, "{LESS}"))?;
                    return Ok(None);
                }
                b"--help" | b"-h" if more => {
                    bu_diag::stdout(|out| writeln!(out, "{MORE}"))?;
                    return Ok(None);
                }
                b"--version" | b"-V" => {
                    bu_diag::stdout(|out| {
                        writeln!(out, "{}", bu_diag::version_line(mode.name(), version))
                    })?;
                    return Ok(None);
                }
                [b'+', cmd @ ..] if !more => {
                    let cmd = if let Some(c) = cmd.strip_prefix(b"+") {
                        opt.all_files = true;
                        c
                    } else {
                        cmd
                    };
                    match cmd {
                        b"G" | b"F" => {
                            opt.end = true;
                            opt.follow = cmd == b"F"
                        }
                        [b'/', p @ ..] => opt.pattern = Some(p.to_vec()),
                        [b'0'..=b'9', ..] if cmd.iter().all(u8::is_ascii_digit) => {
                            opt.start = positive(cmd)? - 1
                        }
                        _ => opt.initial = cmd.to_vec(),
                    }
                }
                [b'+', b'/', pattern @ ..] => opt.pattern = Some(pattern.to_vec()),
                [b'+', n @ ..] => opt.start = positive(n)? - 1,
                b"-" => opt.files.push(arg),
                [b'-', flags @ ..] if !more => opt.less(flags, &mut args)?,
                [b'-', b'0'..=b'9', ..] => opt.lines = Some(positive(&arg.as_bytes()[1..])?),
                [b'-', flags @ ..] => opt.more_options(flags, &mut args)?,
                _ => opt.files.push(arg),
            }
        }
        if opt.tag.is_some() && !opt.files.is_empty() {
            return Err(io::Error::other("tag and file names cannot be combined"));
        }
        if opt.files.is_empty() {
            opt.files.push("-".into())
        }
        Ok(Some(opt))
    }

    fn less(&mut self, flags: &[u8], args: &mut impl Iterator<Item = OsString>) -> io::Result<()> {
        let alias;
        let mut flags = flags;
        let mut value = None;
        if let Some(long) = flags.strip_prefix(b"-") {
            let mut parts = long.splitn(2, |&c| c == b'=');
            let name = parts.next().unwrap_or_default();
            value = parts.next();
            if let Some(c) = short(name) {
                alias = [c];
                flags = &alias
            } else {
                match name {
                    b"mouse" | b"MOUSE" | b"wheel-lines" => {
                        return Err(io::Error::other(format!(
                            "--{}: terminal mouse reports are unavailable",
                            std::str::from_utf8(name).map_err(|_| bad())?
                        )))
                    }
                    b"exit-follow-on-close" => self.close = true,
                    b"file-size" => self.file_size = true,
                    b"follow-name" => self.follow_name = true,
                    b"incsearch" => self.incremental = true,
                    b"no-keypad" => self.no_keypad = true,
                    b"no-histdups" => self.no_duplicates = true,
                    b"no-number-headers" => self.unnumbered = true,
                    b"no-search-header-lines" => self.skip_lines = true,
                    b"no-search-header-columns" => self.skip_columns = true,
                    b"no-search-headers" => {
                        self.skip_columns = true;
                        self.skip_lines = true
                    }
                    b"no-vbell" => self.no_vbell = true,
                    b"proc-backspace" => self.bs = Some(Processing::Normal),
                    b"PROC-BACKSPACE" => self.bs = Some(Processing::Control),
                    b"proc-return" => self.cr = Some(Processing::Normal),
                    b"PROC-RETURN" => self.cr = Some(Processing::Control),
                    b"proc-tab" => self.tab = Some(Processing::Normal),
                    b"PROC-TAB" => self.tab = Some(Processing::Control),
                    b"redraw-on-quit" => self.redraw = true,
                    b"status-line" => self.status_line = true,
                    b"use-backslash" => self.backslash = true,
                    b"use-color" => self.use_color = true,
                    b"wordwrap" => self.wrap = true,
                    _ => {
                        let v = value
                            .map(|v| OsStr::from_bytes(v).to_owned())
                            .or_else(|| args.next())
                            .unwrap_or_default();
                        return self.argument(name, v.as_bytes());
                    }
                }
                return if value.is_some() { Err(bad()) } else { Ok(()) };
            }
        }
        while let Some((&flag, rest)) = flags.split_first() {
            flags = rest;
            match flag {
                b'a' => {
                    self.skip_screen = true;
                    self.skip_target = false
                }
                b'A' => {
                    self.skip_screen = false;
                    self.skip_target = true
                }
                b'B' => self.bounded = true,
                b'c' | b'C' => self.clear = true,
                b'd' => self.dumb = true,
                b'e' | b'E' => {
                    self.quit_eof = flag == b'E';
                    self.quit_again = flag == b'e'
                }
                b'f' => self.force = true,
                b'F' => self.quit = true,
                b'g' | b'G' => {
                    self.one_match = flag == b'g';
                    self.no_highlight = flag == b'G'
                }
                b'i' | b'I' => {
                    self.smart = flag == b'i';
                    self.ignore = flag == b'I'
                }
                b'J' => self.status = true,
                b'K' => self.quit_intr = true,
                b'L' => self.no_open = true,
                b'm' | b'M' => self.style = flag,
                b'n' | b'N' => {
                    self.no_lines = flag == b'n';
                    self.number = flag == b'N'
                }
                b'q' | b'Q' => {
                    self.quiet = true;
                    self.silent = flag == b'Q'
                }
                b'r' | b'R' => {
                    self.raw = flag == b'r';
                    self.color = flag == b'R'
                }
                b's' => self.squeeze = true,
                b'S' => self.chop = true,
                b'u' => self.special = Processing::Raw,
                b'U' => self.special = Processing::Control,
                b'w' | b'W' => {
                    self.unread = true;
                    self.any_unread = flag == b'W'
                }
                b'X' => self.primary = true,
                b'~' => self.blank = true,
                b'0'..=b'9' => {
                    self.window = Amount::parse(&[&[flag][..], flags].concat())?;
                    return Ok(());
                }
                b'b' | b'D' | b'h' | b'j' | b'k' | b'p' | b'P' | b't' | b'T' | b'x' | b'y'
                | b'z' | b'"' | b'#' => {
                    let s = if let Some(v) = value.take() {
                        v
                    } else if flags.is_empty() {
                        return self.argument(&[flag], args.next().ok_or_else(bad)?.as_bytes());
                    } else {
                        flags
                    };
                    let mut arg = Vec::new();
                    let mut iter = s.iter();
                    flags = &[];
                    while let Some(&c) = iter.next() {
                        if c == b'$' {
                            flags = iter.as_slice();
                            break;
                        }
                        if c == b'\\' && self.backslash {
                            arg.push(*iter.next().ok_or_else(bad)?)
                        } else {
                            arg.push(c)
                        }
                    }
                    self.argument(&[flag], &arg)?;
                }
                _ => return Err(io::Error::other("unknown option")),
            }
        }
        if value.is_some() {
            return Err(bad());
        }
        Ok(())
    }

    fn argument(&mut self, name: &[u8], v: &[u8]) -> io::Result<()> {
        match name {
            b"b" => {
                self.buffers = if v == b"-1" {
                    usize::MAX
                } else {
                    positive(v)?.checked_mul(1024).ok_or_else(bad)?
                }
            }
            b"D" => {
                let (&kind, color) = v.split_first().ok_or_else(bad)?;
                self.colors.insert(kind, super::style::color(color)?);
            }
            b"h" => self.back_limit = Some(number(v)?),
            b"j" => self.jump = Amount::parse(v)?,
            b"p" => self.pattern = Some(v.to_vec()),
            b"P" => {
                let (kind, p) = match v {
                    [c @ (b's' | b'm' | b'M' | b'=' | b'w' | b'h'), rest @ ..] => (*c, rest),
                    _ => (b's', v),
                };
                self.prompts.insert(kind, p.to_vec());
            }
            b"t" => self.tag = Some(v.to_vec()),
            b"T" => self.tags = OsString::from_vec(v.to_vec()),
            b"x" => self.tabs = tabs(v)?,
            b"y" => self.forward_limit = Some(number(v)?),
            b"z" => self.window = Amount::parse(v)?,
            b"\"" => {
                self.quotes = match v {
                    [a] => (*a, *a),
                    [a, b] => (*a, *b),
                    _ => return Err(bad()),
                }
            }
            b"#" => self.shift = Amount::parse(v)?,
            b"k" => {
                if self.secure {
                    return Err(io::Error::other("lesskey disabled in secure mode"));
                }
                let bytes = std::fs::read(OsStr::from_bytes(v)).map_err(|e| {
                    if e.kind() == io::ErrorKind::NotFound {
                        io::Error::other("-k: compiled lesskey format is undocumented")
                    } else {
                        e
                    }
                })?;
                self.keys.load(&lesskey::decode(&bytes)?, false)?;
            }
            b"lesskey-src" | b"lesskey-content" => {
                if self.secure {
                    return Err(io::Error::other("lesskey disabled in secure mode"));
                }
                if name == b"lesskey-src" {
                    self.keys
                        .load(&std::fs::read(OsStr::from_bytes(v))?, false)?
                } else {
                    self.keys.load(v, true)?
                }
            }
            b"header" => {
                let mut nums = [0; 3];
                if v != b"-" {
                    nums = [self.header, self.columns, 1];
                    for (i, s) in v.split(|&c| c == b',').enumerate() {
                        if !s.is_empty() {
                            *nums.get_mut(i).ok_or_else(bad)? = number(s)?
                        }
                    }
                }
                self.header = nums[0];
                self.columns = nums[1];
                self.header_start = nums[2].saturating_sub(1);
                self.chop = self.header != 0 || self.columns != 0 || self.chop;
            }
            b"intr" => {
                self.intr = match v {
                    [c @ 1..=127] => *c,
                    [b'^', b'?'] => 127,
                    [b'^', c] if c & 31 != 0 => c & 31,
                    _ => return Err(bad()),
                }
            }
            b"line-num-width" => self.number_width = number(v)?,
            b"match-shift" => self.match_shift = Amount::parse(v)?,
            b"modelines" => self.modelines = number(v)?,
            b"rscroll" => self.marker = if v == b"-" { Vec::new() } else { v.to_vec() },
            b"search-options" => {
                if v == b"-" {
                    self.modifiers.clear()
                } else if v.iter().all(|c| b"EFKNRW12345".contains(c)) {
                    self.modifiers = v.to_vec()
                } else {
                    return Err(bad());
                }
            }
            b"status-col-width" => self.status_width = positive(v)?,
            _ => return Err(io::Error::other("unknown option")),
        }
        Ok(())
    }
    pub fn target(&self, height: usize) -> usize {
        match self.jump {
            Amount::Fixed(n) if n < 0 => height.saturating_sub(n.unsigned_abs()),
            _ => self
                .jump
                .size(height.saturating_add(1), 1)
                .saturating_sub(1),
        }
        .max(self.header)
        .min(height.saturating_sub(1))
    }
    fn more_options(
        &mut self,
        flags: &[u8],
        args: &mut impl Iterator<Item = OsString>,
    ) -> io::Result<()> {
        let flags: &[u8] = match flags {
            b"-silent" => b"d",
            b"-no-pause" => b"l",
            b"-exit-on-eof" => b"e",
            b"-logical" => b"f",
            b"-clean-print" => b"p",
            b"-print-over" => b"c",
            b"-squeeze" => b"s",
            b"-plain" => b"u",
            b"-lines" => b"n",
            s if s.starts_with(b"-lines=") => {
                self.lines = Some(more_count(&s[b"-lines=".len()..])?);
                return Ok(());
            }
            [b'-', ..] => return Err(usage(&[b"unrecognized option '-", flags, b"'"], true)),
            _ => flags,
        };
        for (i, &flag) in flags.iter().enumerate() {
            match flag {
                b'd' => self.hint = true,
                b'l' => self.no_pause = true,
                b'e' => self.quit = true,
                b'f' => self.logical = true,
                b'p' => self.clear = true,
                b'c' => self.over = true,
                b's' => self.squeeze = true,
                b'u' => (),
                b'n' => {
                    self.lines = Some(if i + 1 < flags.len() {
                        more_count(&flags[i + 1..])?
                    } else if let Some(value) = args.next() {
                        more_count(value.as_bytes())?
                    } else {
                        return Err(usage(&[b"option requires an argument -- 'n'"], true));
                    });
                    break;
                }
                _ => return Err(usage(&[b"invalid option -- '", &[flag], b"'"], true)),
            }
        }
        Ok(())
    }
}
