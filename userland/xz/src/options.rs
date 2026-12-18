//! xz(1), options, custom compressor filter chains, and environment.
use super::*;
use bu_xz::{FinderKind, Search};
pub(super) type Usage<T> = Result<T, &'static str>;
pub(super) fn number(s: &[u8]) -> Usage<usize> {
    if s.is_empty() {
        return Err("Invalid number");
    }
    s.iter().try_fold(0usize, |v, b| {
        if b.is_ascii_digit() {
            v.checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as usize))
                .ok_or("Value is too large")
        } else {
            Err("Invalid number")
        }
    })
}
fn bounded(s: &[u8], min: usize, max: usize) -> Usage<usize> {
    let n = number(s)?;
    if (min..=max).contains(&n) {
        Ok(n)
    } else {
        Err("Value outside the allowed range")
    }
}
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
pub(super) fn ram() -> usize {
    bu_sys::configuration::physical_memory().unwrap_or(512 * MIB)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "freebsd")))]
pub(super) fn ram() -> usize {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
        })
        .map_or(512 * MIB, |n| n.saturating_mul(1024))
}
fn bytes(s: &[u8]) -> Usage<usize> {
    let cut = s.iter().take_while(|b| b.is_ascii_digit()).count();
    let scale = match &s[cut..] {
        b"" => 1,
        b"KiB" | b"K" | b"k" => 1024,
        b"MiB" | b"M" | b"m" => MIB,
        b"GiB" | b"G" | b"g" => 1024 * MIB,
        _ => return Err("Invalid size suffix"),
    };
    number(&s[..cut])?
        .checked_mul(scale)
        .ok_or("Size is too large")
}
fn memory(s: &[u8]) -> Usage<usize> {
    match s {
        b"max" => Ok(0),
        _ => {
            if let Some(n) = s.strip_suffix(b"%") {
                Ok(ram() / 100 * bounded(n, 1, 100)?)
            } else {
                bytes(s)
            }
        }
    }
}

#[derive(Default)]
struct Chain {
    count: usize,
    last: bool,
}
impl Chain {
    fn add(&mut self, o: &mut Options, key: &[u8], args: &[u8]) -> Usage<()> {
        if self.last || self.count == 4 {
            return Err("Unsupported filter chain or filter options");
        }
        if key == b"delta" {
            if self.count == 3 {
                return Err("Maximum number of filters is four");
            }
            o.delta[self.count] = if args.is_empty() {
                1
            } else {
                bounded(
                    args.strip_prefix(b"dist=").ok_or("Invalid Delta option")?,
                    1,
                    256,
                )?
            };
        } else {
            self.last = true;
            o.lzma1 = key == b"lzma1";
            o.level = 6;
            o.extreme = false;
            let (mut lc, mut lp, mut pb) = (3, 0, 2);
            let mut search = Search::default();
            for pair in args.split(|b| *b == b',').filter(|p| !p.is_empty()) {
                let split = pair
                    .iter()
                    .position(|b| *b == b'=')
                    .ok_or("Invalid filter option")?;
                let v = &pair[split + 1..];
                match &pair[..split] {
                    b"preset" => {
                        o.extreme = v.ends_with(b"e");
                        o.level = bounded(v.strip_suffix(b"e").unwrap_or(v), 0, 9)? as u8;
                        search = Search::default();
                        (lc, lp, pb) = (3, 0, 2);
                    }
                    b"dict" => {
                        search.dict = bytes(v)?;
                        if !(4096..=u32::MAX as usize).contains(&search.dict) {
                            return Err("Invalid dictionary size");
                        }
                    }
                    b"lc" => lc = bounded(v, 0, 4)?,
                    b"lp" => lp = bounded(v, 0, 4)?,
                    b"pb" => pb = bounded(v, 0, 4)?,
                    b"mode" => {
                        search.fast = Some(match v {
                            b"fast" => true,
                            b"normal" => false,
                            _ => return Err("Invalid compression mode"),
                        })
                    }
                    b"mf" => {
                        search.finder = Some(match v {
                            b"bt2" => FinderKind::Bt2,
                            b"bt3" => FinderKind::Bt3,
                            b"bt4" => FinderKind::Bt4,
                            b"hc3" => FinderKind::Hc3,
                            b"hc4" => FinderKind::Hc4,
                            _ => return Err("Invalid match finder"),
                        })
                    }
                    b"depth" => search.depth = bounded(v, 0, u32::MAX as usize)?,
                    b"nice" => search.nice = bounded(v, 2, 273)?,
                    _ => return Err("Invalid LZMA option"),
                }
            }
            if lc + lp > 4 {
                return Err("The sum of lc and lp must not exceed 4");
            }
            let minimum = match search.finder {
                Some(FinderKind::Bt2) => 2,
                Some(FinderKind::Hc3 | FinderKind::Bt3) => 3,
                _ => 4,
            };
            if search.nice != 0 && search.nice < minimum {
                return Err("Nice length too small for match finder");
            }
            o.search = search;
            // LZMA specification, properties byte.
            o.prop = ((pb * 5 + lp) * 9 + lc) as u8;
        }
        self.count += 1;
        Ok(())
    }
}
fn splits(value: &[u8]) -> Usage<Vec<usize>> {
    let mut list = vec![];
    for item in value.split(|b| *b == b',') {
        if list.last() == Some(&0) {
            return Err("Only the last block size may be zero");
        }
        let item = item.strip_prefix(b"0:").unwrap_or(item);
        let n = if item.is_empty() {
            *list.last().ok_or("Missing block size")?
        } else {
            bytes(item)?
        };
        list.push(n)
    }
    Ok(list)
}

impl Command {
    fn arg(&mut self, k: u8, v: &[u8]) -> Usage<()> {
        match k {
            b'S' => {
                if v.is_empty() || v.contains(&b'/') {
                    return Err("Invalid filename suffix");
                }
                self.suffix = Some(OsString::from_vec(v.to_vec()));
            }
            b'F' => {
                self.opt.format = match v {
                    b"auto" => Format::Auto,
                    b"xz" => Format::Xz,
                    b"lzma" | b"alone" => Format::Lzma,
                    b"raw" => Format::Raw,
                    b"lzip" => Format::Lzip,
                    _ => return Err("Unsupported file format"),
                }
            }
            b'C' => {
                self.opt.check = match v {
                    b"none" => 0,
                    b"crc32" => 1,
                    b"crc64" => 4,
                    b"sha256" => 10,
                    _ => return Err("Unsupported integrity check"),
                }
            }
            b'M' => {
                let n = memory(v)?;
                self.decode = n;
                self.compress = n;
                self.opt.mt_memory = n;
            }
            b'T' => {
                self.opt.threads = bounded(v.strip_prefix(b"+").unwrap_or(v), 0, 16384)?;
                self.opt.threaded_one = v == b"+1";
            }
            _ => return Err("Unrecognized option"),
        }
        Ok(())
    }
    fn flag(&mut self, k: u8, chain: &mut Chain) -> Usage<()> {
        match k {
            b'z' => self.mode = Mode::Compress,
            b'd' => self.mode = Mode::Decode,
            b't' => self.mode = Mode::Test,
            b'l' => self.mode = Mode::List,
            b'f' => self.force = true,
            b'c' => self.stdout = true,
            b'k' => self.keep = true,
            b'q' => self.verbose = (self.verbose - 1).max(-2),
            b'v' => self.verbose = (self.verbose + 1).min(2),
            b'Q' => self.no_warn = true,
            b'h' | b'H' | b'V' => self.info = k,
            b'0'..=b'9' | b'e' => {
                if chain.count != 0 {
                    self.opt.search = Search::default();
                    self.opt.delta = [0; 3];
                    self.opt.prop = Options::default().prop;
                    self.opt.lzma1 = false;
                    *chain = Chain::default();
                }
                if k == b'e' {
                    self.opt.extreme = true
                } else {
                    self.opt.level = k - b'0'
                }
            }
            _ => return Err("Unrecognized option"),
        }
        Ok(())
    }
    fn parse_args(
        &mut self,
        mut args: impl Iterator<Item = OsString>,
        chain: &mut Chain,
        environment: bool,
    ) -> Usage<()> {
        while let Some(arg) = args.next() {
            let raw = arg.as_bytes();
            if raw == b"--" {
                if environment {
                    break;
                }
                self.files.extend(args);
                break;
            }
            if raw == b"-" || !raw.starts_with(b"-") {
                if environment {
                    continue;
                }
                self.files.push(arg);
                continue;
            }
            if let Some(long) = raw.strip_prefix(b"--") {
                let mut parts = long.splitn(2, |b| *b == b'=');
                let key = parts.next().unwrap();
                let attached = parts.next();
                let mut value = || {
                    attached
                        .map(|v| OsString::from_vec(v.to_vec()))
                        .or_else(|| args.next())
                        .ok_or("Option requires an argument")
                };
                match key {
                    b"x86" | b"powerpc" | b"ia64" | b"arm" | b"armthumb" | b"sparc" | b"arm64"
                    | b"riscv" => return Err(bu_xz::BCJ),
                    b"lzma1" | b"lzma2" | b"delta" => {
                        chain.add(&mut self.opt, key, attached.unwrap_or_default())?
                    }
                    b"files" | b"files0" => {
                        if self.names.is_some() {
                            return Err("Only one file list may be specified");
                        }
                        self.names = Some((
                            attached.map(|v| OsString::from_vec(v.to_vec())),
                            if key == b"files" { b'\n' } else { 0 },
                        ));
                    }
                    b"format" => self.arg(b'F', value()?.as_bytes())?,
                    b"check" => self.arg(b'C', value()?.as_bytes())?,
                    b"threads" => self.arg(b'T', value()?.as_bytes())?,
                    b"suffix" => self.arg(b'S', value()?.as_bytes())?,
                    b"memlimit" | b"memory" => self.arg(b'M', value()?.as_bytes())?,
                    b"memlimit-compress" => self.compress = memory(value()?.as_bytes())?,
                    b"memlimit-decompress" => self.decode = memory(value()?.as_bytes())?,
                    b"memlimit-mt-decompress" => self.opt.mt_memory = memory(value()?.as_bytes())?,
                    b"block-size" => self.opt.block_size = bytes(value()?.as_bytes())?,
                    b"block-list" => self.blocks = splits(value()?.as_bytes())?,
                    b"flush-timeout" => {
                        self.timeout = bounded(value()?.as_bytes(), 0, i32::MAX as usize)?
                    }
                    _ if attached.is_some() => return Err("Unexpected option argument"),
                    b"single-stream" => {
                        self.opt.single = true;
                        self.keep = true
                    }
                    b"ignore-check" => self.opt.ignore_check = true,
                    b"no-sparse" => self.sparse = false,
                    b"no-adjust" => self.no_adjust = true,
                    b"robot" => self.robot = true,
                    b"info-memory" => self.info = b'M',
                    _ => self.flag(
                        match key {
                            b"compress" => b'z',
                            b"decompress" | b"uncompress" => b'd',
                            b"test" => b't',
                            b"list" => b'l',
                            b"keep" => b'k',
                            b"force" => b'f',
                            b"stdout" | b"to-stdout" => b'c',
                            b"fast" => b'0',
                            b"best" => b'9',
                            b"extreme" => b'e',
                            b"quiet" => b'q',
                            b"verbose" => b'v',
                            b"no-warn" => b'Q',
                            b"help" => b'h',
                            b"long-help" => b'H',
                            b"version" => b'V',
                            _ => return Err("Unrecognized option"),
                        },
                        chain,
                    )?,
                }
            } else {
                for (i, &k) in raw.iter().enumerate().skip(1) {
                    if b"SFCTM".contains(&k) {
                        if i + 1 < raw.len() {
                            self.arg(k, &raw[i + 1..])?
                        } else {
                            self.arg(
                                k,
                                args.next().ok_or("Option requires an argument")?.as_bytes(),
                            )?
                        }
                        break;
                    }
                    self.flag(k, chain)?
                }
            }
            if self.info != 0 {
                break;
            }
        }
        Ok(())
    }
    pub(super) fn parse(name: &str, argv: impl Iterator<Item = OsString>) -> Usage<Self> {
        let legacy = matches!(name, "lzma" | "unlzma" | "lzcat");
        let mut c = Self {
            mode: if matches!(name, "xz" | "lzma") {
                Mode::Compress
            } else {
                Mode::Decode
            },
            opt: Options {
                format: if legacy { Format::Lzma } else { Format::Auto },
                ..Options::default()
            },
            stdout: name.ends_with("cat"),
            sparse: true,
            ..Self::default()
        };
        let mut chain = Chain::default();
        for var in ["XZ_DEFAULTS", "XZ_OPT"] {
            if let Some(v) = env::var_os(var) {
                c.parse_args(
                    v.as_bytes()
                        .split(|b| b.is_ascii_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(|v| OsString::from_vec(v.to_vec())),
                    &mut chain,
                    true,
                )?;
            }
        }
        c.parse_args(argv.skip(1), &mut chain, false)?;
        if c.info != 0 {
            return Ok(c);
        }
        if c.robot && c.mode != Mode::List {
            return Err(
                "In robot mode, only listing, memory information, and version are supported",
            );
        }
        if c.files.is_empty() && c.names.is_none() {
            c.files.push("-".into())
        }
        if c.names.as_ref().is_some_and(|(file, _)| file.is_none())
            && c.files.iter().any(|p| p == "-")
        {
            return Err("Cannot read data and filenames from standard input");
        }
        let o = &mut c.opt;
        o.passthrough = c.stdout && c.force && c.mode == Mode::Decode;
        if o.format == Format::Raw && chain.count == 0 && c.verbose >= 0 {
            eprintln!("{name}: Using a preset in raw mode is discouraged.\n{name}: The exact options of the presets may vary between software versions.")
        }
        if c.mode == Mode::Compress || o.format == Format::Raw {
            if chain.count != 0
                && (!chain.last
                    || (o.format == Format::Lzma && (chain.count != 1 || !o.lzma1))
                    || (o.lzma1 && !matches!(o.format, Format::Raw | Format::Lzma)))
            {
                return Err("Unsupported filter chain or filter options");
            }
            if o.format == Format::Raw
                && !c.stdout
                && c.mode != Mode::Test
                && c.suffix.is_none()
                && (c.names.is_some() || c.files.iter().any(|p| p != "-"))
            {
                return Err("With --format=raw, --suffix=.SUF is required unless writing to standard output");
            }
        }
        if c.mode == Mode::Compress {
            if o.format == Format::Lzip {
                return Err("Compression of lzip files (.lz) is not supported");
            }
            if o.dict() > 1536 * MIB {
                return Err("Invalid dictionary size");
            }
            if c.timeout > 0 || matches!(o.format, Format::Lzma | Format::Raw) {
                o.threads = 1;
                o.threaded_one = false
            }
            if c.timeout > 0 && (o.lzma1 || o.format == Format::Lzma) {
                return Err("The LZMA1 filter does not support flushing");
            }
            o.memory = c.compress;
            if c.compress != 0 {
                let need = o.worker_memory();
                if need > c.compress {
                    if c.no_adjust || o.format == Format::Raw {
                        return Err(c.memory_error(name, need));
                    }
                    o.threads = 1;
                    o.threaded_one = false;
                    let old = o.dict();
                    if o.encoder_memory() > c.compress {
                        let mut n = old.min(c.compress / 6) / MIB;
                        while n != 0 {
                            o.search.dict = n * MIB;
                            if o.encoder_memory() <= c.compress {
                                break;
                            }
                            n -= 1;
                        }
                        if n == 0 {
                            return Err(
                                "Memory usage limit is too low for the given filter setup.",
                            );
                        }
                        if c.verbose >= 0 {
                            eprintln!("{name}: Adjusted the dictionary size from {} MiB to {} MiB to fit the memory usage limit of {} MiB",old.div_ceil(MIB),n,c.compress.div_ceil(MIB))
                        }
                    }
                }
            }
        } else {
            o.memory = c.decode
        }
        Ok(c)
    }
    fn memory_error(&self, name: &str, need: usize) -> &'static str {
        if self.verbose > -2 {
            eprintln!("{name}: Memory usage limit is too low for the given filter setup.\n{name}: {} MiB of memory is required. The limit is {} MiB.",need.div_ceil(MIB),self.compress.div_ceil(MIB))
        }
        ""
    }
}
