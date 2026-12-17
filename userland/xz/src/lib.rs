//! xz(1) daily interface shared by the six invocation names.
use bu_xz::{Format, Listing, Meter, Options, MIB};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, FileTimes, Metadata, OpenOptions, Permissions},
    io::{self, IsTerminal, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
    process::ExitCode,
};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Compress,
    Decode,
    List,
}
struct Command {
    opt: Options,
    mode: Mode,
    stdout: bool,
    keep: bool,
    files: Vec<OsString>,
}
type Usage<T> = Result<T, &'static str>;
fn number(s: &[u8]) -> Usage<usize> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or("Invalid number")
}
fn memory(s: &[u8]) -> Usage<usize> {
    let cut = s.iter().take_while(|b| b.is_ascii_digit()).count();
    let scale = match &s[cut..] {
        b"" => 1,
        b"KiB" | b"K" | b"k" => 1024,
        b"MiB" | b"M" | b"m" => MIB,
        b"GiB" | b"G" | b"g" => 1024 * MIB,
        _ => return Err("Invalid memory limit"),
    };
    match number(&s[..cut])? {
        0 => Ok(Options::default().memory),
        n => n.checked_mul(scale).ok_or("Memory limit is too large"),
    }
}
fn parse(name: &str) -> Usage<Option<Command>> {
    let mut args = env::args_os().skip(1);
    let mut cmd = Command {
        mode: if matches!(name, "xz" | "lzma") {
            Mode::Compress
        } else {
            Mode::Decode
        },
        stdout: name.ends_with("cat"),
        keep: false,
        files: vec![],
        opt: Options::default(),
    };
    if matches!(name, "lzma" | "unlzma" | "lzcat") {
        cmd.opt.format = Format::Lzma
    }
    while let Some(arg) = args.next() {
        let raw = arg.as_bytes();
        if raw == b"--" {
            cmd.files.extend(args);
            break;
        }
        if raw == b"-" || !raw.starts_with(b"-") {
            cmd.files.push(arg);
            continue;
        }
        if let Some(long) = raw.strip_prefix(b"--") {
            let split = long.iter().position(|&b| b == b'=');
            let key = &long[..split.unwrap_or(long.len())];
            let mut value = || match split {
                Some(i) => Ok(OsString::from_vec(long[i + 1..].to_vec())),
                None => args.next().ok_or("Option requires an argument"),
            };
            match key {
                b"x86" | b"powerpc" | b"ia64" | b"arm" | b"armthumb" | b"sparc" | b"arm64"
                | b"riscv" => return Err("BCJ filters are not supported: the .xz format document does not specify their conversions"),
                b"format" => {
                    cmd.opt.format = match value()?.as_bytes() {
                        b"lzma" => Format::Lzma,
                        b"xz" => Format::Xz,
                        b"auto" => Format::Auto,
                        _ => return Err("Unsupported file format"),
                    }
                }
                b"threads" => cmd.opt.threads = number(value()?.as_bytes())?,
                b"memlimit" => cmd.opt.memory = memory(value()?.as_bytes())?,
                _ if split.is_some() => return Err("Unexpected option argument"),
                b"decompress" | b"uncompress" => cmd.mode = Mode::Decode,
                b"list" => cmd.mode = Mode::List,
                b"keep" => cmd.keep = true,
                b"stdout" | b"to-stdout" => cmd.stdout = true,
                b"extreme" => cmd.opt.extreme = true,
                b"fast" => cmd.opt.level = 0,
                b"best" => cmd.opt.level = 9,
                b"help" => return Ok(None),
                _ => return Err("Unrecognized option"),
            }
        } else {
            for (i, &b) in raw.iter().enumerate().skip(1) {
                match b {
                    b'h' => return Ok(None),
                    b'd' => cmd.mode = Mode::Decode,
                    b'l' => cmd.mode = Mode::List,
                    b'k' => cmd.keep = true,
                    b'c' => cmd.stdout = true,
                    b'e' => cmd.opt.extreme = true,
                    b'0'..=b'9' => cmd.opt.level = b - b'0',
                    b'T' | b'M' => {
                        let next;
                        let value = if i + 1 < raw.len() {
                            &raw[i + 1..]
                        } else {
                            next = args.next().ok_or(if b == b'T' {
                                "Missing thread count"
                            } else {
                                "Missing memory limit"
                            })?;
                            next.as_bytes()
                        };
                        if b == b'T' {
                            cmd.opt.threads = number(value)?;
                        } else {
                            cmd.opt.memory = memory(value)?;
                        }
                        break;
                    }
                    _ => return Err("Unrecognized option"),
                }
            }
        }
    }
    if cmd.files.is_empty() {
        cmd.files.push("-".into())
    }
    Ok(Some(cmd))
}

fn target(path: &Path, cmd: &Command) -> io::Result<OsString> {
    let name = path.as_os_str().as_bytes();
    if cmd.mode == Mode::Compress {
        let (suffix, tar) = if cmd.opt.format == Format::Lzma {
            (".lzma", ".tlz")
        } else {
            (".xz", ".txz")
        };
        if name.ends_with(suffix.as_bytes()) || name.ends_with(tar.as_bytes()) {
            return Err(io::Error::other(
                "File already has a compressed suffix, skipping",
            ));
        }
        let mut result = path.as_os_str().to_owned();
        result.push(suffix);
        return Ok(result);
    }
    for suffix in [".xz", ".lzma", ".txz", ".tlz"] {
        if let Some(base) = name.strip_suffix(suffix.as_bytes()) {
            if base.is_empty() || base.ends_with(b"/") {
                break;
            }
            let mut result = OsString::from_vec(base.to_vec());
            if suffix.starts_with(".t") {
                result.push(".tar")
            }
            return Ok(result);
        }
    }
    Err(io::Error::other("Filename has an unknown suffix, skipping"))
}
fn same(meta: &Metadata, path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.ino() == meta.ino() && m.dev() == meta.dev())
}
fn convert(
    input: impl Read,
    mut output: impl Write,
    cmd: &Command,
    meter: &mut Meter,
) -> io::Result<()> {
    if cmd.mode == Mode::Decode {
        bu_xz::decode(input, &mut output, cmd.opt, meter)?
    } else {
        bu_xz::encode(input, &mut output, cmd.opt)?
    }
    output.flush()
}
fn process(path: &Path, cmd: &Command, meter: &mut Meter) -> io::Result<()> {
    if (cmd.stdout || path == Path::new("-"))
        && cmd.mode == Mode::Compress
        && io::stdout().is_terminal()
    {
        return Err(io::Error::other(
            "Refusing to write compressed data to a terminal",
        ));
    }
    if path == Path::new("-") {
        if cmd.mode == Mode::Decode && io::stdin().is_terminal() {
            return Err(io::Error::other(
                "Refusing to read compressed data from a terminal",
            ));
        }
        return convert(io::stdin().lock(), io::stdout().lock(), cmd, meter);
    }
    if cmd.stdout {
        return convert(File::open(path)?, io::stdout().lock(), cmd, meter);
    }
    let meta = if cmd.keep {
        fs::metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    if !meta.is_file() {
        return Err(io::Error::other("Not a regular file, skipping"));
    }
    if !cmd.keep && (meta.nlink() != 1 || meta.mode() & 0o7000 != 0) {
        return Err(io::Error::other(
            "Multiple links or special mode bits, skipping",
        ));
    }
    let dest = target(path, cmd)?;
    let input = File::open(path)?;
    let src = input.metadata()?;
    if (src.dev(), src.ino()) != (meta.dev(), meta.ino()) {
        return Err(io::Error::other("Input file changed"));
    }
    // Exclusive creation rejects existing files and destination symlinks.
    let out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&dest)?;
    let created = out.metadata()?;
    let result = (|| {
        convert(input, &out, cmd, meter)?;
        if (created.uid(), created.gid()) != (src.uid(), src.gid()) {
            fchown(&out, Some(src.uid()), Some(src.gid()))?;
        }
        out.set_permissions(Permissions::from_mode(src.mode() & 0o777))?;
        out.set_times(
            FileTimes::new()
                .set_accessed(src.accessed()?)
                .set_modified(src.modified()?),
        )?;
        out.sync_all()
    })();
    drop(out);
    if let Err(e) = result {
        if same(&created, Path::new(&dest)) {
            let _ = fs::remove_file(&dest);
        }
        return Err(e);
    }
    if !cmd.keep {
        if !same(&src, path) || !same(&created, Path::new(&dest)) {
            return Err(io::Error::other("File changed during conversion"));
        }
        fs::remove_file(path)?
    }
    Ok(())
}

fn size(n: u64) -> String {
    let mut v = n as f64;
    for suffix in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        // xz(1) listing uses bytes through four digits (see listing.out).
        if v < 10_000.0 {
            return if suffix == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {suffix}")
            };
        }
        v /= 1024.0
    }
    unreachable!()
}
fn row(out: &mut impl Write, info: &Listing, name: &[u8]) -> io::Result<()> {
    let ratio = info.compressed as f64 / info.unpacked as f64;
    let ratio = if ratio > 9.999 {
        "---".into()
    } else {
        format!("{ratio:.3}")
    };
    write!(
        out,
        "{:5} {:7} {:>12} {:>12} {:>6}  {:7} ",
        info.streams,
        info.blocks,
        size(info.compressed),
        size(info.unpacked),
        ratio,
        info.check_names()
    )?;
    out.write_all(name)?;
    writeln!(out)
}
#[derive(Default)]
struct Totals {
    files: usize,
    info: Listing,
}
impl Totals {
    fn add(&mut self, path: &OsStr) -> io::Result<()> {
        let stats = bu_xz::list(File::open(path)?)?;
        let mut out = io::stdout().lock();
        if self.files == 0 {
            writeln!(
                out,
                "Strms  Blocks   Compressed Uncompressed  Ratio  Check   Filename"
            )?
        }
        row(&mut out, &stats, path.as_bytes())?;
        self.files += 1;
        self.info.streams += stats.streams;
        self.info.blocks += stats.blocks;
        self.info.compressed = self.info.compressed.saturating_add(stats.compressed);
        self.info.unpacked = self.info.unpacked.saturating_add(stats.unpacked);
        self.info.checks |= stats.checks;
        Ok(())
    }
}

pub fn run(name: &str) -> ExitCode {
    let cmd = match parse(name) {
        Ok(Some(c)) => c,
        Ok(None) => {
            println!(
                "Usage: {name} [OPTION]... [FILE]...
Read a dash or no files from standard input.
  -d, --decompress     Unpack data
  -c, --stdout         Send output to standard output
  -k, --keep           Leave the original file in place
  -l, --list           Inspect XZ indexes in named files
  -0 to -9             Select a compression preset (default 6)
  -e, --extreme        Search longer for matches
  -T0, --threads=0     Choose workers within the memory budget
  --format=lzma        Use the legacy LZMA container
  -M, --memlimit=SIZE  Bound the dictionary and worker budget
  -h, --help           Show this help and exit"
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{name}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let limit = env::var_os("BTEST_STEP_LIMIT").and_then(|s| number(s.as_bytes()).ok());
    let mut meter = Meter::new(limit.map_or(u64::MAX, |v| v as u64));
    let mut totals = Totals::default();
    let mut status = 0;
    for path in &cmd.files {
        let stdin = path == "-";
        let result = if cmd.mode == Mode::List {
            if stdin {
                eprintln!("{name}: --list does not support reading from standard input");
                status = 1;
                continue;
            }
            totals.add(path)
        } else {
            process(Path::new(path), &cmd, &mut meter)
        };
        if let Err(e) = result {
            let mut err = io::stderr().lock();
            // Short errno descriptions, as the other file commands print.
            let msg = bu_diag::file_error(&e);
            if msg.starts_with("BCJ ") {
                let _ = writeln!(err, "{name}: {msg}");
            } else {
                let _ = write!(err, "{name}: ");
                let destination = (e.kind() == io::ErrorKind::AlreadyExists)
                    .then(|| target(Path::new(path), &cmd).ok())
                    .flatten();
                let operand = destination.as_ref().unwrap_or(path);
                let _ = err.write_all(if stdin {
                    b"(stdin)"
                } else {
                    operand.as_bytes()
                });
                let _ = writeln!(err, ": {}", msg.split(" (os error").next().unwrap_or(&msg));
                if let Some(need) = e
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<bu_xz::MemoryNeeded>())
                {
                    let _ = writeln!(
                        err,
                        "{name}: {} MiB of memory is required. The limit is {} MiB.",
                        need.0.div_ceil(MIB),
                        cmd.opt.memory.div_ceil(MIB)
                    );
                }
            }
            if status != 1 {
                status = if msg.ends_with(", skipping") { 2 } else { 1 }
            }
        }
    }
    if totals.files > 1 {
        let mut out = io::stdout().lock();
        if writeln!(
            out,
            "-------------------------------------------------------------------------------"
        )
        .and_then(|_| {
            row(
                &mut out,
                &totals.info,
                format!("{} files", totals.files).as_bytes(),
            )
        })
        .is_err()
        {
            status = 1
        }
    }
    if limit.is_some() {
        eprintln!("BTEST_STEPS={}", meter.steps)
    }
    ExitCode::from(status)
}
