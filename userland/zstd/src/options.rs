//! The command line, zstd(1). Each message in the reference's form was captured
//! from zstd 1.5.7.
use bu_zstd::{Dictionary, Long, Params, Settings, MAX_LEVEL, MIN_LEVEL};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    thread::available_parallelism,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Compress,
    Decompress,
    Test,
    List,
}
pub enum Output {
    /// Next to the input, or in `Options::dir`.
    Beside,
    Stdout,
    File(OsString),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zstd,
    Gzip,
    Xz,
    Lzma,
}
impl Format {
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Zstd => ".zst",
            Self::Gzip => ".gz",
            Self::Xz => ".xz",
            Self::Lzma => ".lzma",
        }
    }
}
/// Where --output-dir-flat and --output-dir-mirror put the outputs.
pub struct Directory {
    pub path: OsString,
    pub mirror: bool,
}

pub struct Options {
    pub mode: Mode,
    pub output: Output,
    pub dir: Option<Directory>,
    pub format: Format,
    pub force: bool,
    pub remove: bool,
    /// 0 is silent, 1 reports errors, 2 adds a summary, and 3 adds details.
    pub display: i32,
    pub progress: Option<bool>,
    pub recursive: bool,
    pub level: i32,
    pub check: bool,
    pub store_size: bool,
    pub store_id: bool,
    /// The exact size of standard input.
    pub stream_size: Option<u64>,
    pub size_hint: Option<u64>,
    pub block: usize,
    pub job: usize,
    pub workers: usize,
    pub rsyncable: bool,
    pub adapt: Option<(i32, i32)>,
    pub long: Option<u32>,
    pub memory: u64,
    pub dictionary: Option<OsString>,
    pub patch_from: Option<OsString>,
    pub sparse: Option<bool>,
    pub pass_through: Option<bool>,
    pub exclude_compressed: bool,
    pub show_params: bool,
    /// --zstd= settings, in order.
    advanced: Vec<(Field, u32)>,
    pub files: Vec<OsString>,
}
#[derive(Clone, Copy)]
enum Field {
    Window,
    Chain,
    Hash,
    Search,
    MinMatch,
    Target,
    Strategy,
    Overlap,
    LongHash,
    LongMinMatch,
    LongBucket,
    LongRate,
}
const FIELDS: &[(&str, Field)] = &[
    ("windowLog", Field::Window),
    ("wlog", Field::Window),
    ("chainLog", Field::Chain),
    ("clog", Field::Chain),
    ("hashLog", Field::Hash),
    ("hlog", Field::Hash),
    ("searchLog", Field::Search),
    ("slog", Field::Search),
    ("minMatch", Field::MinMatch),
    ("mml", Field::MinMatch),
    ("targetLength", Field::Target),
    ("tlen", Field::Target),
    ("strategy", Field::Strategy),
    ("strat", Field::Strategy),
    ("overlapLog", Field::Overlap),
    ("ovlog", Field::Overlap),
    ("ldmHashLog", Field::LongHash),
    ("lhlog", Field::LongHash),
    ("ldmMinMatch", Field::LongMinMatch),
    ("lmml", Field::LongMinMatch),
    ("ldmBucketSizeLog", Field::LongBucket),
    ("lblog", Field::LongBucket),
    ("ldmHashRateLog", Field::LongRate),
    ("lhrlog", Field::LongRate),
];

/// A command line that cannot run.
pub struct Refusal {
    pub message: Vec<u8>,
    /// Follow the message with a short help text.
    pub usage: bool,
    pub status: u8,
}
type Result<T> = std::result::Result<T, Refusal>;
pub fn refuse(status: u8, message: impl Into<Vec<u8>>) -> Refusal {
    Refusal {
        message: message.into(),
        usage: false,
        status,
    }
}
fn incorrect(arg: &[u8]) -> Refusal {
    Refusal {
        usage: true,
        ..refuse(1, [b"Incorrect parameter: ", arg, b" \n"].concat())
    }
}
pub fn out_of_bound() -> Refusal {
    refuse(11, "zstd: error 11 : Parameter is out of bound \n")
}

pub const BRIEF: &str = " [OPTION]... [-o OUTPUT] [INPUT]...
Compress each INPUT to INPUT.zst, or restore it with -d. With no INPUT, or
with -, read standard input and write standard output.
";
const HELP: &str = "
Operation:
  -z, --compress             compress (the default for zstd and zstdmt)
  -d, --decompress           restore the original (the default for unzstd)
  -t, --test                 check compressed inputs and write nothing
  -l, --list                 describe compressed inputs; -v tells more
  -h, -H, --help             show this help
  -V, --version              show the version

Files:
  -c, --stdout               write to standard output
  -o OUTPUT                  write to OUTPUT, all inputs in one
      --output-dir-flat DIR  write the outputs into DIR
      --output-dir-mirror DIR
                             the same, and repeat the inputs' directories
      --filelist FILE        read input names from FILE, one on each line
  -r                         process the files in directories
  -f, --force                replace outputs, follow links, and use terminals
  -k, --keep                 keep inputs (the default)
      --rm                   remove each input after success
      --[no-]sparse          leave holes for zeros in restored files
      --[no-]pass-through    with -d, copy inputs that are not compressed
      --exclude-compressed   skip inputs with the suffix of a compressed file

Compression:
  -1 ... -19                 level, from fastest to smallest (default 3)
      --ultra                allow levels up to 22
      --fast[=N]             faster than level 1
      --long[=N]             find distant repeats, in a window of 2^N bytes
                             (default 27)
      --adapt[=min=N,max=N]  change the level as the output keeps up
      --zstd=NAME=N[,...]    set wlog, clog, hlog, slog, mml, tlen, strat,
                             ovlog, lhlog, lmml, lblog, or lhrlog
      --show-default-cparams show the settings that the level selects
  -TN, --threads=N           use N threads; 0 is one for each core
      --single-thread        use one thread
      --auto-threads=KIND    for -T0, count physical or logical cores
  -BN                        size of each thread's piece of work
      --rsyncable            keep outputs similar when inputs are
  -D DICT                    use a dictionary, for -d also
      --patch-from=FILE      use FILE as a dictionary, for -d also
      --format=FORMAT        write zstd, gzip, xz, or lzma

Frames:
  -C, --[no-]check           store or verify a checksum (the default)
      --[no-]content-size    store the original size (the default)
      --no-dictID            leave out the dictionary's ID
      --stream-size=N        the exact size of standard input, for zstd frames;
                             0 is unknown
      --size-hint=N          the likely size of standard input
      --target-compressed-block-size=N
                             aim for blocks of N bytes
  -MN, --memory=N            memory limit for -d (default 128MiB)

Messages:
  -q, --quiet                show errors only; twice shows nothing
  -v, --verbose              show more
      --[no-]progress        show or hide progress

N may end in KiB or MiB. -d also reads gzip, xz, and lzma data.
";

/// The number of cores that -T0 uses.
fn cores(logical: bool) -> usize {
    let all = available_parallelism().map_or(1, usize::from);
    if logical {
        return all;
    }
    // sysfs(5) lists the threads that share a core. Other hosts report none.
    let mut shared = Vec::new();
    for cpu in 0..all {
        let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/core_cpus_list");
        shared.extend(std::fs::read(path));
    }
    shared.sort();
    shared.dedup();
    if shared.is_empty() {
        all
    } else {
        shared.len()
    }
}

/// Take a decimal number and its suffix from the start of `text`.
fn number(text: &mut &[u8], most: u64) -> Result<u64> {
    let too_large = || refuse(1, "error: numeric value overflows 32-bit unsigned int \n");
    let mut n = 0u64;
    while let Some((&digit @ b'0'..=b'9', rest)) = text.split_first() {
        n = n * 10 + u64::from(digit - b'0');
        if n > most {
            return Err(too_large());
        }
        *text = rest;
    }
    let shift = match text.first() {
        Some(b'K') => 10,
        Some(b'M') => 20,
        _ => return Ok(n),
    };
    let rest = &text[1..];
    let rest = rest.strip_prefix(b"i").unwrap_or(rest);
    *text = rest.strip_prefix(b"B").unwrap_or(rest);
    n <<= shift;
    if n > most {
        return Err(too_large());
    }
    Ok(n)
}
/// The number behind -T, -M, or -B. The reference reads a missing one as zero,
/// and then takes the number in `-T 2` for a file, which --rm removes.
fn attached(flag: u8, text: &mut &[u8]) -> Result<u64> {
    if !text.first().is_some_and(u8::is_ascii_digit) {
        let flag = char::from(flag);
        let text = format!("zstd: -{flag} needs a number right behind it, as in -{flag}2 \n");
        return Err(refuse(1, text));
    }
    number(text, SMALL)
}
const SMALL: u64 = u32::MAX as u64;
/// Sizes of streams may go past 32 bits. The bound leaves room for suffixes.
const LARGE: u64 = 1 << 43;
fn whole(text: &[u8]) -> Result<u64> {
    bounded(text, SMALL)
}
fn bounded(mut text: &[u8], most: u64) -> Result<u64> {
    let digits = text.first().is_some_and(u8::is_ascii_digit);
    let n = number(&mut text, most)?;
    if !digits || !text.is_empty() {
        return Err(refuse(
            1,
            "error: only numeric values with optional suffixes K, KB, KiB, M, MB, MiB are allowed \n",
        ));
    }
    Ok(n)
}
fn integer(text: &[u8]) -> Option<i32> {
    std::str::from_utf8(text).ok()?.parse().ok()
}
/// The argument that follows an option.
fn following(args: &mut impl Iterator<Item = OsString>) -> Result<OsString> {
    let arg = args
        .next()
        .ok_or_else(|| refuse(1, "error: missing command argument \n"))?;
    if arg.as_bytes().starts_with(b"-") {
        return Err(refuse(
            1,
            "error: command cannot be separated from its argument by another command \n",
        ));
    }
    Ok(arg)
}

impl Options {
    /// None means that a help or version request is done.
    pub fn parse(
        name: &str,
        version: &str,
        args: impl Iterator<Item = OsString>,
    ) -> Result<Option<Self>> {
        let mut o = Self::new(name);
        match o.read(name, version, args) {
            Ok(ready) => Ok(ready.then_some(o)),
            // -q leaves out the help text.
            Err(e) => Err(Refusal {
                usage: e.usage && o.display >= 2,
                ..e
            }),
        }
    }

    fn new(name: &str) -> Self {
        let cat = name == "zstdcat";
        Self {
            mode: match name {
                "unzstd" | "zstdcat" => Mode::Decompress,
                _ => Mode::Compress,
            },
            output: if cat { Output::Stdout } else { Output::Beside },
            dir: None,
            format: Format::Zstd,
            force: cat,
            remove: false,
            display: if cat { 1 } else { 2 },
            progress: None,
            recursive: false,
            level: 3,
            check: true,
            store_size: true,
            store_id: true,
            stream_size: None,
            size_hint: None,
            block: 0,
            job: 0,
            workers: (cores(true) / 4).clamp(1, 4),
            rsyncable: false,
            adapt: None,
            long: None,
            memory: 0,
            dictionary: None,
            patch_from: None,
            sparse: None,
            pass_through: None,
            exclude_compressed: false,
            show_params: false,
            advanced: Vec::new(),
            files: Vec::new(),
        }
    }

    /// False means that a help or version request is done.
    fn read(
        &mut self,
        name: &str,
        version: &str,
        args: impl Iterator<Item = OsString>,
    ) -> Result<bool> {
        let o = self;
        let mut threads = (name == "zstdmt").then_some(0);
        o.environment(&mut threads);
        let (mut ultra, mut single, mut logical, mut named) = (false, false, false, false);
        let mut args = args.skip(1);
        while let Some(arg) = args.next() {
            let whole_arg = arg.as_bytes().to_vec();
            let b = &whole_arg[..];
            if !b.starts_with(b"-") || b == b"-" {
                o.files.push(arg);
                named = true;
                continue;
            }
            if b == b"--" {
                for file in args.by_ref() {
                    o.files.push(file);
                    named = true;
                }
                break;
            }
            if !b.starts_with(b"--") {
                let mut s = &b[1..];
                while let Some((&flag, rest)) = s.split_first() {
                    if flag.is_ascii_digit() {
                        let end = s.iter().take_while(|c| c.is_ascii_digit()).count();
                        o.level = integer(&s[..end]).unwrap_or(i32::MAX);
                        s = &s[end..];
                        continue;
                    }
                    s = rest;
                    match flag {
                        b'd' => o.mode = Mode::Decompress,
                        b'z' => o.mode = Mode::Compress,
                        b't' => o.mode = Mode::Test,
                        b'l' => o.mode = Mode::List,
                        b'c' => o.output = Output::Stdout,
                        b'o' => o.output = Output::File(following(&mut args)?),
                        b'D' => o.dictionary = Some(following(&mut args)?),
                        b'k' => o.remove = false,
                        b'C' => o.check = true,
                        b'q' => o.display -= 1,
                        b'v' => o.display += 1,
                        b'f' => o.force = true,
                        b'r' => o.recursive = true,
                        b'T' => threads = Some(attached(flag, &mut s)?),
                        b'M' => o.memory = attached(flag, &mut s)?,
                        b'B' => o.job = attached(flag, &mut s)? as usize,
                        b'h' | b'H' => return help(name),
                        b'V' => return o.version(name, version),
                        _ => return Err(incorrect(&[b'-', flag])),
                    }
                }
                continue;
            }
            let (key, value) = match b.iter().position(|&c| c == b'=') {
                Some(at) => (&b[..at], Some(&b[at + 1..])),
                None => (b, None),
            };
            let mut text = || match value {
                Some(v) => Ok(OsStr::from_bytes(v).to_owned()),
                None => following(&mut args),
            };
            match (key, value) {
                (b"--help", None) => return help(name),
                (b"--version", None) => return o.version(name, version),
                (b"--compress", None) => o.mode = Mode::Compress,
                (b"--decompress" | b"--uncompress", None) => o.mode = Mode::Decompress,
                (b"--test", None) => o.mode = Mode::Test,
                (b"--list", None) => o.mode = Mode::List,
                (b"--stdout" | b"--to-stdout", None) => o.output = Output::Stdout,
                (b"--force", None) => o.force = true,
                (b"--keep", None) => o.remove = false,
                (b"--rm", None) => o.remove = true,
                (b"--quiet", None) => o.display -= 1,
                (b"--verbose", None) => o.display += 1,
                (b"--progress", None) => o.progress = Some(true),
                (b"--no-progress", None) => o.progress = Some(false),
                (b"--ultra", None) => ultra = true,
                (b"--fast", None) => o.level = -1,
                (b"--fast", Some(v)) => {
                    let n = whole(v)
                        .ok()
                        .filter(|&n| n != 0)
                        .ok_or_else(|| incorrect(b))?;
                    o.level = -(n.min(u64::from(MIN_LEVEL.unsigned_abs())) as i32);
                }
                (b"--long", None) => o.long = Some(27),
                (b"--long", Some(v)) => {
                    let n = whole(v).map_err(|_| incorrect(b))? as u32;
                    if !(10..=31).contains(&n) {
                        return Err(out_of_bound());
                    }
                    o.long = Some(n);
                }
                (b"--adapt", None) => o.adapt = Some((1, 19)),
                (b"--adapt", Some(v)) => {
                    o.adapt = Some(limits(v).ok_or_else(|| incorrect(b))?);
                }
                (b"--zstd", Some(v)) => o.advance(v).ok_or_else(|| incorrect(b))?,
                (b"--threads", _) => threads = Some(whole(text()?.as_bytes())?),
                (b"--single-thread", None) => single = true,
                // The reference takes any other word for physical.
                (b"--auto-threads", _) => logical = text()? == "logical",
                (b"--rsyncable", None) => o.rsyncable = true,
                (b"--check", None) => o.check = true,
                (b"--no-check", None) => o.check = false,
                (b"--content-size", None) => o.store_size = true,
                (b"--no-content-size", None) => o.store_size = false,
                (b"--no-dictID", None) => o.store_id = false,
                (b"--memory", _) => o.memory = whole(text()?.as_bytes())?,
                (b"--stream-size", _) => o.stream_size = Some(bounded(text()?.as_bytes(), LARGE)?),
                (b"--size-hint", _) => o.size_hint = Some(bounded(text()?.as_bytes(), LARGE)?),
                (b"--target-compressed-block-size", _) => {
                    o.block = whole(text()?.as_bytes())? as usize;
                }
                (b"--patch-from", _) => o.patch_from = Some(text()?),
                (b"--sparse", None) => o.sparse = Some(true),
                (b"--no-sparse", None) => o.sparse = Some(false),
                (b"--pass-through", None) => o.pass_through = Some(true),
                (b"--no-pass-through", None) => o.pass_through = Some(false),
                (b"--exclude-compressed", None) => o.exclude_compressed = true,
                (b"--show-default-cparams", None) => o.show_params = true,
                // zstd(1): this has an effect on Windows only.
                (b"--priority", Some(b"rt")) => {}
                (b"--filelist", _) => {
                    let list = text()?;
                    let data = std::fs::read(&list).map_err(|_| {
                        refuse(
                            1,
                            [b"zstd: error reading ", list.as_bytes(), b" \n"].concat(),
                        )
                    })?;
                    let lines = data.split(|&c| c == b'\n').filter(|line| !line.is_empty());
                    o.files
                        .extend(lines.map(|line| OsString::from_vec(line.to_vec())));
                    named = true;
                }
                (b"--output-dir-flat" | b"--output-dir-mirror", _) => {
                    let path = text()?;
                    if path.is_empty() {
                        return Err(refuse(1, "error: output dir cannot be empty string (did you mean to pass '.' instead?)\n"));
                    }
                    let mirror = key == b"--output-dir-mirror";
                    o.dir = Some(Directory { path, mirror });
                }
                (b"--format", Some(v)) => {
                    o.format = match v {
                        b"zstd" => Format::Zstd,
                        b"gzip" => Format::Gzip,
                        b"xz" => Format::Xz,
                        b"lzma" => Format::Lzma,
                        _ => return Err(incorrect(b)),
                    }
                }
                _ => return Err(incorrect(b)),
            }
        }
        if let Some(n) = threads {
            o.workers = match n {
                0 => cores(logical),
                n => n.min(256) as usize,
            };
        }
        if single {
            o.workers = 1;
        }
        let high = if ultra { MAX_LEVEL } else { 19 };
        if o.level > high {
            if o.display >= 2 {
                eprintln!("Warning : compression level higher than max, reduced to {high} ");
            }
            o.level = high;
        }
        if o.dictionary.is_some() && o.patch_from.is_some() {
            return Err(refuse(
                1,
                "error : can't use -D and --patch-from=# at the same time \n",
            ));
        }
        if o.patch_from.is_some() && o.files.len() > 1 {
            return Err(refuse(
                1,
                "error : can't use --patch-from=# on multiple files \n",
            ));
        }
        if o.adapt.is_some() && single {
            return Err(refuse(
                1,
                "zstd: error 1 : Adaptive mode is not compatible with single thread mode \n \n",
            ));
        }
        if o.show_params && matches!(o.mode, Mode::Decompress | Mode::Test) {
            return Err(refuse(
                1,
                "error : can't use --show-default-cparams in decompression mode \n",
            ));
        }
        let restore = matches!(o.mode, Mode::Decompress | Mode::Test);
        if o.mode == Mode::Compress && !o.settings(None, None).1
            || restore && (1..1024).contains(&o.memory)
        {
            return Err(out_of_bound());
        }
        if !named {
            o.files.push("-".into());
        }
        Ok(true)
    }

    fn environment(&mut self, threads: &mut Option<u64>) {
        let ignore = |name: &str, value: &OsStr, kind: &str| {
            let head = format!("Ignore environment variable setting {name}=");
            let tail = format!(": not a valid {kind} value \n");
            let _ = io::stderr()
                .write_all(&[head.as_bytes(), value.as_bytes(), tail.as_bytes()].concat());
        };
        if let Some(v) = env::var_os("ZSTD_CLEVEL").filter(|v| !v.is_empty()) {
            match integer(v.as_bytes()) {
                Some(n) => self.level = n.max(MIN_LEVEL),
                None => ignore("ZSTD_CLEVEL", &v, "integer"),
            }
        }
        if let Some(v) = env::var_os("ZSTD_NBTHREADS").filter(|v| !v.is_empty()) {
            match whole(v.as_bytes()) {
                Ok(n) => *threads = Some(n),
                Err(_) => ignore("ZSTD_NBTHREADS", &v, "unsigned"),
            }
        }
    }

    /// With -q the version stands alone, for scripts.
    fn version(&self, name: &str, version: &str) -> Result<bool> {
        let line = if self.display < 2 && name != "zstdcat" {
            version.to_owned()
        } else {
            bu_diag::version_line(name, version)
        };
        print(&format!("{line}\n"))
    }

    fn advance(&mut self, list: &[u8]) -> Option<()> {
        for item in list.split(|&c| c == b',') {
            let at = item.iter().position(|&c| c == b'=')?;
            let (_, field) = FIELDS
                .iter()
                .find(|(name, _)| name.as_bytes() == &item[..at])?;
            let value = whole(&item[at + 1..]).ok()?;
            self.advanced.push((*field, value as u32));
        }
        Some(())
    }

    /// How to compress an input of `size` bytes, and whether every value is
    /// in the range that the manual gives.
    pub fn settings<'a>(
        &self,
        size: Option<u64>,
        dictionary: Option<&'a Dictionary>,
    ) -> (Settings<'a>, bool) {
        let level = match self.adapt {
            Some((low, high)) => self.level.clamp(low, high),
            None => self.level,
        };
        let mut s = Settings::new(level, size.or(self.size_hint));
        s.size = size;
        s.checksum = self.check;
        s.store_size = self.store_size;
        s.store_id = self.store_id;
        s.dictionary = dictionary;
        s.workers = self.workers;
        s.job = self.job;
        s.block = self.block;
        s.rsyncable = self.rsyncable;
        s.adapt = self.adapt.map(|(low, high)| (level, low, high));
        if self.adapt.is_some() {
            s.params.window = 23;
        }
        // An older version is useful only while the window covers it.
        let old = if self.patch_from.is_some() {
            dictionary.map_or(0, |d| d.len() as u64)
        } else {
            0
        };
        let span = |n: u64| (64 - n.saturating_sub(1).leading_zeros()).clamp(10, 31);
        let mut long = self.long;
        if old != 0 {
            s.params.window = span(old + size.unwrap_or(1 << s.params.window));
            if s.params.window > s.params.chain {
                long = long.or(Some(s.params.window));
            }
        }
        if let Some(window) = long {
            s.params.window = window;
        }
        let mut distant = Long::new(s.params.window);
        let mut valid = true;
        for &(field, n) in &self.advanced {
            let p = &mut s.params;
            match field {
                Field::Window => p.window = n,
                Field::Chain => p.chain = n,
                Field::Hash => p.hash = n,
                Field::Search => p.search = n,
                Field::MinMatch => p.min_match = n,
                Field::Target => p.target = n,
                Field::Strategy => p.strategy = n,
                Field::Overlap => {
                    valid &= n <= 9;
                    s.overlap = n;
                }
                Field::LongHash => distant.hash = n,
                Field::LongMinMatch => distant.min_match = n,
                Field::LongBucket => distant.bucket = n,
                Field::LongRate => distant.rate = n,
            }
        }
        valid &= s.params.valid() && distant.valid();
        s.long = long.map(|_| distant);
        // A larger window than the whole input would only cost memory.
        if let Some(n) = size.filter(|_| valid) {
            s.params.window = s.params.window.min(span(n + old));
        }
        (s, valid)
    }

    /// The largest window that decoding accepts.
    pub fn window_limit(&self) -> u64 {
        match (self.memory, self.long) {
            (0, Some(log)) => (1 << log).max(128 << 20),
            (0, None) if self.patch_from.is_some() => 1 << 31,
            (0, None) => 128 << 20,
            (n, _) => n,
        }
    }

    /// The settings of --show-default-cparams.
    pub fn defaults(&self, size: Option<u64>) -> Params {
        Params::new(self.level, size)
    }
}

/// The bounds of --adapt, as `min=1,max=9`.
fn limits(list: &[u8]) -> Option<(i32, i32)> {
    let (mut low, mut high) = (1, 19);
    for item in list.split(|&c| c == b',') {
        if let Some(n) = item.strip_prefix(b"min=") {
            low = integer(n)?;
        } else {
            high = integer(item.strip_prefix(b"max=")?)?;
        }
    }
    (MIN_LEVEL <= low && low <= high && high <= MAX_LEVEL).then_some((low, high))
}

fn print(text: &str) -> Result<bool> {
    match io::stdout().write_all(text.as_bytes()) {
        Ok(()) => Ok(false),
        Err(e) => Err(refuse(1, format!("zstd: {e}\n"))),
    }
}
fn help(name: &str) -> Result<bool> {
    print(&format!("Usage: {name}{BRIEF}{HELP}"))
}
