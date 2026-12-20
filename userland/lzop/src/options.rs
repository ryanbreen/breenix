//! Option names and meanings as the lzop 1.04 binary accepts and lists them.
use bu_opt::{Arg, OptionValue, Spec};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

pub const HELP: &str = "Usage: lzop [OPTION]... [FILE]...
Compress each FILE into FILE.lzo, or reverse that, and keep the input.
With no FILE, or with -, read standard input and write standard output.
  -1, --fast             Use the fastest level
  -2 to -6               Use the default level, 3
  -7, -8, -9, --best     Search longer for smaller output
  -d, --decompress       Restore the original data
  -x, --extract          Like -d -P -p: restore stored paths here
  -t, --test             Check the data and write nothing
  -l, --list             Print the sizes, ratio, and name of each member
  -c, --stdout           Write to standard output
  -o, --output FILE      Write everything to FILE
  -p[DIR], --path DIR    Put output files in DIR (default: the current one)
  -f, --force            Replace output files, and allow output to a terminal
  -k, --keep             Keep the input files (default)
  -U, --unlink           Remove each input file after success
  -n, --no-name          Name the output after the input file (default)
  -N, --name             Name the output as the compressed file says
  -P                     Store and restore relative paths
  -S, --suffix SUFFIX    Use SUFFIX in place of .lzo
  -F, --no-checksum      Neither store nor check sums of the data
  -C, --checksum         Store an Adler-32 sum (default). Twice: also of
                         the compressed data
      --crc32            Store CRC-32 sums in place of Adler-32 sums
      --filter NUMBER    Compress differences between bytes NUMBER apart
      --no-mode          Do not restore permissions from the compressed file
      --no-time          Do not restore the time from the compressed file
      --no-stdin         Do not read standard input when no FILE is named
      --no-warn          Print no warnings
      --ignore-warn      Print no warnings, and exit with 0 despite them
  -T, --threads NUMBER   Accepted for compatibility. One thread does the work
  -q, --quiet            Print errors only
  -v, --verbose          Name each file
  -h, --help             Print this text
  -L, --license          Print the license
  -V, --version          Print the release
The variable LZOP can hold options that do not select an operation or file.
";

const SPECS: &[Spec] = &[
    Spec::new("fast", Some('1'), Arg::Flag),
    Spec::short_only("2", '2'),
    Spec::short_only("3", '3'),
    Spec::short_only("4", '4'),
    Spec::short_only("5", '5'),
    Spec::short_only("6", '6'),
    Spec::short_only("7", '7'),
    Spec::short_only("8", '8'),
    Spec::new("best", Some('9'), Arg::Flag),
    Spec::new("decompress", Some('d'), Arg::Flag),
    Spec::new("uncompress", None, Arg::Flag),
    Spec::new("extract", Some('x'), Arg::Flag),
    Spec::new("test", Some('t'), Arg::Flag),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("stdout", Some('c'), Arg::Flag),
    Spec::new("to-stdout", None, Arg::Flag),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("path", None, Arg::Required),
    // The empty name keeps -p apart from --path, which requires a value.
    Spec::new("", Some('p'), Arg::Optional),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("keep", Some('k'), Arg::Flag),
    Spec::new("unlink", Some('U'), Arg::Flag),
    Spec::new("delete", None, Arg::Flag),
    Spec::new("no-name", Some('n'), Arg::Flag),
    Spec::new("name", Some('N'), Arg::Flag),
    Spec::short_only("P", 'P'),
    Spec::new("suffix", Some('S'), Arg::Required),
    Spec::new("no-checksum", Some('F'), Arg::Flag),
    Spec::new("checksum", Some('C'), Arg::Flag),
    Spec::new("crc32", None, Arg::Flag),
    Spec::new("filter", None, Arg::Required),
    Spec::new("no-mode", None, Arg::Flag),
    Spec::new("no-time", None, Arg::Flag),
    Spec::new("no-stdin", None, Arg::Flag),
    Spec::new("no-warn", None, Arg::Flag),
    Spec::new("ignore-warn", None, Arg::Flag),
    Spec::new("threads", Some('T'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", None, Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("license", Some('L'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

/// What the reference refuses in LZOP, out of the names above.
const NOT_IN_ENVIRONMENT: &[&str] = &[
    "decompress",
    "uncompress",
    "extract",
    "test",
    "list",
    "stdout",
    "to-stdout",
    "output",
    "path",
    "",
    "force",
    "suffix",
    "filter",
    "help",
    "license",
    "version",
];

/// The greatest of the modes given wins, in any order of the options.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Compress,
    Decompress,
    Test,
    List,
    Help,
    License,
    Version,
}

/// Where the name of an output file comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Names {
    Input,
    Stored,
    Path,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Warnings {
    Show,
    Hide,
    Ignore,
}

pub struct Options {
    pub mode: Mode,
    pub level: u8,
    pub names: Names,
    pub stdout: bool,
    pub output: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    pub force: bool,
    pub unlink: bool,
    keep: bool,
    /// Starts with a dot.
    pub suffix: Option<Vec<u8>>,
    /// 1 for a sum of the plain data, and 2 to add one of the packed data.
    pub sums: u8,
    asked_for_sums: u8,
    pub crc: bool,
    pub filter: u32,
    pub restore_mode: bool,
    pub restore_time: bool,
    pub stdin: bool,
    pub warnings: Warnings,
    pub quiet: bool,
    pub verbose: u8,
    /// -o, -p, and -S may each be given once.
    once: [bool; 3],
}

impl Options {
    fn new() -> Self {
        Self {
            mode: Mode::Compress,
            level: 3,
            names: Names::Input,
            stdout: false,
            output: None,
            dir: None,
            force: false,
            unlink: false,
            keep: false,
            suffix: None,
            sums: 1,
            asked_for_sums: 0,
            crc: false,
            filter: 0,
            restore_mode: true,
            restore_time: true,
            stdin: true,
            warnings: Warnings::Show,
            quiet: false,
            verbose: 0,
            once: [false; 3],
        }
    }

    fn once(&mut self, option: usize) -> Result<(), OsString> {
        if std::mem::replace(&mut self.once[option], true) {
            let name = ["-o", "-p", "-S"][option];
            return Err(format!("option '{name}' more than once given").into());
        }
        Ok(())
    }

    fn select(&mut self, mode: Mode) {
        self.mode = self.mode.max(mode);
    }

    fn apply(&mut self, option: &OptionValue) -> Result<(), OsString> {
        let value = option.value.unwrap_or_default();
        match option.name {
            "fast" => self.level = 1,
            "best" => self.level = 9,
            "decompress" | "uncompress" => self.select(Mode::Decompress),
            "extract" => {
                self.once(1)?;
                self.select(Mode::Decompress);
                self.names = Names::Path;
                self.dir = Some(PathBuf::new());
            }
            "test" => self.select(Mode::Test),
            "list" => self.select(Mode::List),
            "help" => self.select(Mode::Help),
            "license" => self.select(Mode::License),
            "version" => self.select(Mode::Version),
            "stdout" | "to-stdout" => self.stdout = true,
            "output" => {
                self.once(0)?;
                self.output = Some(value.into());
            }
            "path" | "" => {
                self.once(1)?;
                self.dir = Some(value.into());
            }
            "force" => self.force = true,
            "keep" => self.keep = true,
            "unlink" | "delete" => self.unlink = true,
            "no-name" => self.names = Names::Input,
            "name" => self.names = Names::Stored,
            "P" => self.names = Names::Path,
            "suffix" => {
                self.once(2)?;
                self.suffix = Some(suffix(value)?);
            }
            "no-checksum" => (self.sums, self.asked_for_sums) = (0, 0),
            "checksum" => {
                self.asked_for_sums = (self.asked_for_sums + 1).min(2);
                self.sums = self.asked_for_sums;
            }
            "crc32" => {
                self.crc = true;
                self.sums = self.sums.max(1);
            }
            "filter" => match number(value) {
                Some(n @ 0..=16) => self.filter = n,
                _ => return Err(wrong("invalid filter: ", value)),
            },
            "threads" => match number(value) {
                Some(1..) => {}
                _ => return Err(wrong("invalid number of threads: ", value)),
            },
            "no-mode" => self.restore_mode = false,
            "no-time" => self.restore_time = false,
            "no-stdin" => self.stdin = false,
            "no-warn" => self.warnings = Warnings::Hide,
            "ignore-warn" => self.warnings = Warnings::Ignore,
            // The later of -q and -v wins.
            "quiet" | "silent" => (self.quiet, self.verbose) = (true, 0),
            "verbose" => {
                self.quiet = false;
                self.verbose = self.verbose.saturating_add(1);
            }
            digit => self.level = digit.parse().expect("a level"),
        }
        Ok(())
    }
}

fn number(value: &OsStr) -> Option<u32> {
    let digits = value.to_str()?;
    digits.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
    digits.parse().ok()
}

fn wrong(reason: &str, value: &OsStr) -> OsString {
    let mut message = OsString::from(reason);
    message.push(value);
    message
}

/// Suffixes of other formats, which the reference refuses in any letter case.
const ARCHIVES: &[&str] = &[
    "ace", "arc", "arj", "bz", "bz2", "gz", "lha", "lzh", "nrv", "rar", "raw", "sz", "tar", "taz",
    "tbz", "tgz", "tnv", "tsz", "upx", "z", "zip", "zoo",
];
/// Bytes that it refuses anywhere in a suffix.
const NOT_IN_SUFFIX: &[u8] = b"\x07\t\n\r *+./=?\\";

fn suffix(value: &OsStr) -> Result<Vec<u8>, OsString> {
    let bytes = value.as_bytes();
    let name = bytes.strip_prefix(b".").unwrap_or(bytes);
    let taken = ARCHIVES
        .iter()
        .any(|a| name.eq_ignore_ascii_case(a.as_bytes()));
    if name.is_empty()
        || taken
        || name.starts_with(b"-")
        || name.iter().any(|b| NOT_IN_SUFFIX.contains(b))
    {
        let mut message = wrong("invalid suffix '", value);
        message.push("'");
        return Err(message);
    }
    Ok([b".", name].concat())
}

fn environment(options: &mut Options, value: &OsStr) -> Result<(), OsString> {
    let words: Vec<OsString> = value
        .as_bytes()
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty())
        .map(|word| OsStr::from_bytes(word).to_owned())
        .collect();
    for word in &words {
        if word == "-" || word == "--" || !word.as_bytes().starts_with(b"-") {
            let mut message = wrong("invalid string '", word);
            message.push("' in environment variable 'LZOP'");
            return Err(message);
        }
        let parsed = bu_opt::parse_native(SPECS, std::slice::from_ref(word), true, |_| false)?;
        for option in &parsed.options {
            if NOT_IN_ENVIRONMENT.contains(&option.name) {
                return Err("illegal option in environment variable 'LZOP'".into());
            }
            options.apply(option)?;
        }
    }
    Ok(())
}

/// Returns the options and the operands. No operand stands for `-`.
pub fn parse(args: &[OsString]) -> Result<(Options, Vec<&OsStr>), OsString> {
    let mut options = Options::new();
    if let Some(value) = std::env::var_os("LZOP") {
        environment(&mut options, &value)?;
    }
    let parsed = bu_opt::getopt_native(SPECS, args)?;
    for option in &parsed.options {
        options.apply(option)?;
        if matches!(options.mode, Mode::Help | Mode::License | Mode::Version) {
            return Ok((options, Vec::new()));
        }
    }
    let files = parsed.operands;
    let [output, path, suffix] = options.once;
    let given = [
        ("-c", options.stdout),
        ("-o", output),
        ("-p", path),
        ("-S", suffix),
    ];
    for (i, (first, _)) in given.iter().enumerate().take(2).filter(|(_, g)| g.1) {
        if let Some((second, _)) = given[i + 1..].iter().find(|g| g.1) {
            return Err(format!("cannot use both '{first}' and '{second}'").into());
        }
    }
    if options.stdout && options.unlink && !options.keep && !options.force {
        return Err("both '-c' and '-U' given (use '-f' to force)".into());
    }
    if files.iter().any(|f| *f == "-") && files.len() > 1 {
        return Err("no filename allowed when reading from stdin".into());
    }
    if files.is_empty() && !options.stdin {
        return Err("nothing to do !".into());
    }
    options.unlink &= !options.keep;
    Ok((options, files))
}
