#![forbid(unsafe_code)]
mod examine;
mod inside;

use bu_magic::{Limits, Tests};
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: file [OPTION]... FILE...
Say what each FILE holds. - reads standard input.
  -v, --version               Print the release.
  -z, --uncompress            Look inside gzip, bzip2, xz, and ZIP files.
  -Z, --uncompress-noreport   Look inside, and leave the compression out.
  -b, --brief                 Leave out the file names.
  -e, --exclude TEST          Skip a test: ascii, compress, elf, encoding, soft,
                              tar, or text. apptype, cdf, csv, json, simh, and
                              tokens are accepted.
      --exclude-quiet TEST    The same, and ignore an unknown name.
  -f, --files-from LIST       Read file names from LIST, one per line.
  -F, --separator TEXT        Print TEXT after the file name instead of a colon.
  -i, --mime                  Print the MIME type and character set.
      --mime-type             Print the MIME type.
      --mime-encoding         Print the character set.
      --apple                 Print the Apple creator and type codes.
      --extension             Print the usual file name extensions.
  -k, --keep-going            Print every answer, not only the first.
  -L, --dereference           Follow symbolic links.
  -h, --no-dereference        Describe symbolic links themselves.
  -n, --no-buffer             Write after each file.
  -N, --no-pad                Do not align the descriptions.
  -0, --print0                Put a NUL after the file name. Twice, put one after
                              the description too.
  -p, --preserve-date         Put back the access time.
  -P, --parameter NAME=VALUE  Set a limit: bytes, encoding, elf_notes, elf_phnum,
                              elf_shnum, or elf_shsize. indir, magwarn, name, and
                              regex are accepted.
  -r, --raw                   Do not escape unprintable characters.
  -s, --special-files         Read block and character devices.
  -S, --no-sandbox            Accepted. There is no sandbox.
  -E                          Fail when a file cannot be found.
      --help                  Show this summary.
The formats are built in, so -C, -c, -d, -l, and -m are not supported.
";

const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
    Spec::new("magic-file", Some('m'), Arg::Required),
    Spec::new("uncompress", Some('z'), Arg::Flag),
    Spec::new("uncompress-noreport", Some('Z'), Arg::Flag),
    Spec::new("brief", Some('b'), Arg::Flag),
    Spec::new("checking-printout", Some('c'), Arg::Flag),
    Spec::new("exclude", Some('e'), Arg::Required),
    Spec::new("exclude-quiet", None, Arg::Required),
    Spec::new("files-from", Some('f'), Arg::Required),
    Spec::new("separator", Some('F'), Arg::Required),
    Spec::new("mime", Some('i'), Arg::Flag),
    Spec::new("apple", None, Arg::Flag),
    Spec::new("extension", None, Arg::Flag),
    Spec::new("mime-type", None, Arg::Flag),
    Spec::new("mime-encoding", None, Arg::Flag),
    Spec::new("keep-going", Some('k'), Arg::Flag),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("dereference", Some('L'), Arg::Flag),
    Spec::new("no-dereference", Some('h'), Arg::Flag),
    Spec::new("no-buffer", Some('n'), Arg::Flag),
    Spec::new("no-pad", Some('N'), Arg::Flag),
    Spec::new("print0", Some('0'), Arg::Flag),
    Spec::new("preserve-date", Some('p'), Arg::Flag),
    Spec::new("parameter", Some('P'), Arg::Required),
    Spec::new("raw", Some('r'), Arg::Flag),
    Spec::new("special-files", Some('s'), Arg::Flag),
    Spec::new("no-sandbox", Some('S'), Arg::Flag),
    Spec::new("compile", Some('C'), Arg::Flag),
    Spec::new("debug", Some('d'), Arg::Flag),
    Spec::short_only("errors", 'E'),
];

/// These choose or print the reference's database of formats.
const FORMAT_OPTIONS: [&str; 5] = [
    "magic-file",
    "checking-printout",
    "list",
    "compile",
    "debug",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Inside {
    No,
    Report,
    Only,
}

#[derive(Clone)]
struct Settings {
    brief: bool,
    mime_type: bool,
    charset: bool,
    apple: bool,
    extension: bool,
    keep_going: bool,
    follow: bool,
    devices: bool,
    raw: bool,
    pad: bool,
    flush: bool,
    keep_time: bool,
    strict: bool,
    nuls: u8,
    separator: OsString,
    inside: Inside,
    compressed: bool,
    tests: Tests,
    limits: Limits,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            brief: false,
            mime_type: false,
            charset: false,
            apple: false,
            extension: false,
            keep_going: false,
            follow: false,
            devices: false,
            raw: false,
            pad: true,
            flush: false,
            keep_time: false,
            strict: false,
            nuls: 0,
            separator: ":".into(),
            inside: Inside::No,
            compressed: true,
            tests: Tests::default(),
            limits: Limits::default(),
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("file");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    // Lists that come before a wrong option are still answered.
    let (parsed, usage) = bu_opt::getopt_partial(OPTIONS, &args);
    let mut information = None;
    let mut listed = false;
    let mut refused = false;
    for option in &parsed.options {
        match option.name {
            "help" | "version" => {
                information = Some(option.name);
                break;
            }
            "files-from" => listed = true,
            name if FORMAT_OPTIONS.contains(&name) => refused = true,
            _ => {}
        }
    }
    let nothing = parsed.operands.is_empty() && !listed && !refused;
    if nothing && usage.is_ok() && information.is_none() {
        return diag.usage("missing file operand", 1);
    }
    let mut settings = Settings {
        follow: std::env::var_os("POSIXLY_CORRECT").is_some(),
        ..Settings::default()
    };
    let mut failed = false;
    let result = bu_diag::stdout(|out| {
        let mut detection_is_set = false;
        for option in parsed.options {
            let value = option.value.unwrap_or_default();
            match option.name {
                // A list is read here, with the options before it.
                "files-from" => {
                    failed |= list(&settings, value, out)?;
                    detection_is_set = true;
                }
                "help" | "version" => return Ok(()),
                name if FORMAT_OPTIONS.contains(&name) => {
                    let reason = "is not supported: the formats are built in";
                    return Err(io::Error::other(format!("option '--{name}' {reason}")));
                }
                // The first list settles how files are examined. Options that
                // arrange the answers still count after it.
                "brief" | "no-buffer" | "no-pad" | "parameter" | "print0" | "separator" => {
                    settings.set(option.name, value)?
                }
                // A wrong value is still an error.
                _ if detection_is_set => settings.clone().set(option.name, value)?,
                _ => settings.set(option.name, value)?,
            }
        }
        if usage.is_ok() {
            failed |= group(&settings, &parsed.operands, out)?;
        }
        Ok(())
    });
    match information {
        Some("help") if result.is_ok() => diag.help(HELP, 0),
        Some(_) if result.is_ok() => diag.version(env!("CARGO_PKG_VERSION"), 0),
        _ => match usage {
            Err(e) if result.is_ok() => diag.usage_os(&e, 1),
            _ => diag.finish(result, failed.into()),
        },
    }
}

impl Settings {
    fn set(&mut self, name: &str, value: &OsStr) -> io::Result<()> {
        match name {
            "uncompress" => self.inside = Inside::Report,
            "uncompress-noreport" => self.inside = Inside::Only,
            "brief" => self.brief = true,
            "exclude" | "exclude-quiet" => {
                if !self.exclude(value.as_bytes()) && name == "exclude" {
                    let value = bu_diag::option_value(value);
                    return Err(io::Error::other(format!("unknown test '{value}'")));
                }
            }
            "separator" => self.separator = value.to_owned(),
            "mime" => (self.mime_type, self.charset) = (true, true),
            "mime-type" => self.mime_type = true,
            "mime-encoding" => self.charset = true,
            "apple" => self.apple = true,
            "extension" => self.extension = true,
            "keep-going" => self.keep_going = true,
            "dereference" => self.follow = true,
            "no-dereference" => self.follow = false,
            "no-buffer" => self.flush = true,
            "no-pad" => self.pad = false,
            "print0" => self.nuls = self.nuls.saturating_add(1),
            "preserve-date" => self.keep_time = true,
            "parameter" => {
                if self.limit(value.as_bytes()).is_none() {
                    let value = bu_diag::option_value(value);
                    return Err(io::Error::other(format!("Unknown param {value}")));
                }
            }
            "raw" => self.raw = true,
            "special-files" => self.devices = true,
            "errors" => self.strict = true,
            _ => {}
        }
        Ok(())
    }
    /// Escape each byte that is not printing ASCII. What a file holds is shown so.
    fn escaped(&self, text: Vec<u8>) -> Vec<u8> {
        if self.raw {
            return text;
        }
        let mut shown = Vec::with_capacity(text.len());
        for b in text {
            let plain = b == b' ' || b.is_ascii_graphic();
            octal(b, plain, &mut shown).expect("a vector takes every write");
        }
        shown
    }
    fn exclude(&mut self, test: &[u8]) -> bool {
        match test {
            b"ascii" | b"text" => self.tests.text = false,
            b"compress" => self.compressed = false,
            b"elf" => self.tests.elf_details = false,
            b"encoding" => self.tests.encoding = false,
            b"soft" => self.tests.formats = false,
            b"tar" => self.tests.tar = false,
            b"apptype" | b"cdf" | b"csv" | b"json" | b"simh" | b"tokens" => {}
            _ => return false,
        }
        true
    }
    /// Only leading digits count, so a value without digits is 0.
    fn limit(&mut self, setting: &[u8]) -> Option<()> {
        let equals = setting.iter().position(|&b| b == b'=')?;
        let (name, value) = (&setting[..equals], &setting[equals + 1..]);
        let digits = value.iter().take_while(|b| b.is_ascii_digit());
        let value = digits.fold(0usize, |n, b| {
            n.saturating_mul(10).saturating_add(usize::from(b - b'0'))
        });
        let limits = &mut self.limits;
        match name {
            b"bytes" => limits.bytes = value,
            b"encoding" => limits.encoding = value,
            b"elf_notes" => limits.elf_notes = value,
            b"elf_phnum" => limits.elf_phnum = value,
            b"elf_shnum" => limits.elf_shnum = value,
            b"elf_shsize" => limits.elf_shsize = value as u64,
            b"indir" | b"magwarn" | b"name" | b"regex" => {}
            _ => return None,
        }
        Some(())
    }
}

/// With --no-buffer each name is answered before the next one is read, so no
/// width is known to align to.
fn list(settings: &Settings, path: &OsStr, out: &mut impl Write) -> io::Result<bool> {
    let failure = |e| {
        let (path, reason) = (bu_diag::option_value(path), bu_diag::file_error(&e));
        io::Error::other(format!("Cannot open `{path}' ({reason})"))
    };
    let input = bu_io::input(path).map_err(failure)?;
    let (names, failed) = each_name(settings, input, failure, out)?;
    Ok(failed | group(settings, &names, out)?)
}

/// No system opens a path this long, so the rest of one is not kept.
const NAME_LIMIT: usize = 8192;
/// The memory for names that wait to be aligned. A longer list is aligned in
/// parts.
const NAMES_LIMIT: usize = 1 << 20;

/// Gives the names that are still to be answered.
fn each_name(
    settings: &Settings,
    mut input: impl BufRead,
    failure: impl Fn(io::Error) -> io::Error,
    out: &mut impl Write,
) -> io::Result<(Vec<OsString>, bool)> {
    let mut names = Vec::new();
    let mut held = 0;
    let mut line = Vec::new();
    let mut failed = false;
    loop {
        let mut start = (&mut input).take(NAME_LIMIT as u64);
        if start.read_until(b'\n', &mut line).map_err(&failure)? == 0 {
            return Ok((names, failed));
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        } else if line.len() == NAME_LIMIT {
            input.skip_until(b'\n').map_err(&failure)?;
        }
        // A name cannot hold a NUL, so one ends it.
        let end = line.iter().position(|&b| b == 0).unwrap_or(line.len());
        let name = OsStr::from_bytes(&line[..end]).to_owned();
        if settings.flush {
            failed |= answer(settings, &name, 0, out)?;
        } else {
            held += name.len() + size_of::<OsString>();
            names.push(name);
        }
        if held >= NAMES_LIMIT {
            failed |= group(settings, &names, out)?;
            names.clear();
            held = 0;
        }
        line.clear();
    }
}

fn group(
    settings: &Settings,
    names: &[impl AsRef<OsStr>],
    out: &mut impl Write,
) -> io::Result<bool> {
    let widths = names
        .iter()
        .map(|name| label(name.as_ref(), settings.raw).1);
    let widest = widths.max().unwrap_or(0);
    let mut failed = false;
    for name in names {
        failed |= answer(settings, name.as_ref(), widest, out)?;
    }
    Ok(failed)
}

fn answer(
    settings: &Settings,
    name: &OsStr,
    widest: usize,
    out: &mut impl Write,
) -> io::Result<bool> {
    let (text, failed) = examine::describe(settings, name);
    let (label, width) = label(name, settings.raw);
    // A name of combining marks has no width, and still has a label.
    if !settings.brief && (widest != 0 || !label.is_empty()) {
        out.write_all(if name == "-" { b"/dev/stdin" } else { &label })?;
        if settings.nuls > 0 {
            out.write_all(b"\0")?;
        }
        if settings.nuls < 2 {
            out.write_all(settings.separator.as_bytes())?;
            let pad = if settings.pad {
                widest.saturating_sub(width)
            } else {
                0
            };
            bu_io::pad(out, b' ', pad + 1)?;
        }
    }
    // The names and link targets in an answer are shown like labels, unless
    // the answer has a byte that is not UTF-8.
    let text = match std::str::from_utf8(&text) {
        Ok(text) => self::label(text.as_ref(), settings.raw).0,
        Err(_) => settings.escaped(text),
    };
    out.write_all(&text)?;
    out.write_all(if settings.nuls < 2 { b"\n" } else { b"\0" })?;
    if settings.flush {
        out.flush()?;
    }
    Ok(failed)
}

fn octal(byte: u8, plain: bool, out: &mut impl Write) -> io::Result<()> {
    if plain {
        out.write_all(&[byte])
    } else {
        write!(out, "\\{byte:03o}")
    }
}

/// A name as it is shown, and its width in columns. A byte that is not UTF-8
/// counts four columns, the size of its escape, even when it is shown raw.
fn label(name: &OsStr, raw: bool) -> (Vec<u8>, usize) {
    let mut shown = Vec::with_capacity(name.len());
    let mut width = 0;
    for chunk in name.as_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            let columns = bu_locale::wcwidth(c);
            let plain = bu_locale::Class::Print.matches(c);
            let mut bytes = [0; 4];
            for &b in c.encode_utf8(&mut bytes).as_bytes() {
                octal(b, plain || raw, &mut shown).expect("a vector takes every write");
                width += if plain || raw { 0 } else { 4 };
            }
            if plain || raw {
                width += usize::try_from(columns).unwrap_or(1);
            }
        }
        for &b in chunk.invalid() {
            octal(b, raw, &mut shown).expect("a vector takes every write");
            width += 4;
        }
    }
    (shown, width)
}

#[test]
fn bad_bytes_in_a_name_are_escaped_and_counted() {
    let name = OsStr::from_bytes(b"caf\xc3\xa9\t\xff");
    assert_eq!(label(name, false), (b"caf\xc3\xa9\\011\\377".to_vec(), 12));
    assert_eq!(label(name, true), (name.as_bytes().to_vec(), 9));
}

#[test]
fn a_list_is_read_in_bounded_parts() {
    let answers = |list: &mut dyn BufRead| {
        let mut out = Vec::new();
        let settings = Settings::default();
        let (names, _) = each_name(&settings, list, |e| e, &mut out).unwrap();
        group(&settings, &names, &mut out).unwrap();
        out
    };
    // One endless name is cut, and the next line is still a name.
    let long = io::repeat(b'x').take(16 << 20);
    let out = answers(&mut io::BufReader::new(long.chain(&b"\n/\n"[..])));
    assert!(out.len() < 4 * NAME_LIMIT, "{} bytes", out.len());
    assert!(out.ends_with(b" directory\n"));
    // The first answers do not wait for the width of the last name.
    let list = ["/\n".repeat(50_000), "/./././.".into()].concat();
    assert!(answers(&mut list.as_bytes()).starts_with(b"/: directory\n"));
}
