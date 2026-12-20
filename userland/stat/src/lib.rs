#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_fmt::escape;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_time::{Timestamp, Zone};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
    process::ExitCode,
};

const HELP: &str = "Usage: stat [OPTION]... FILE...
Show metadata for each named file, or use - for standard input.
  -L, --dereference      Inspect link targets
  -f, --file-system      Describe the containing volume
  -c, --format=FMT       Print FMT and a newline for each operand
      --printf=FMT       Process backslash escapes and omit the extra newline
      --cached=MODE      Request default, always or never caching
  -t, --terse            Print a compact record
      --help             Display this text
      --version          Print the release

File fields: %n name, %N link display, %Qn quoted name, %s bytes, %i inode,
%a octal mode, %A permissions, %f raw mode, %F type, %h links, %b blocks,
%B bytes/block, %o I/O size, %u %g numeric owner/group, %U %G names,
%d %D device, %r %R special device, %t %T major/minor, %m mount,
%w %x %y %z birth, access, modification and change times (uppercase for seconds).
Volume fields: %n name, %i ID, %t %T type, %l name limit, %s %S block sizes,
%b %f %a total, free and available blocks, %c %d total and free inodes.
";
const OPTIONS: &[Spec] = &[
    Spec::new("dereference", Some('L'), Arg::Flag),
    Spec::new("file-system", Some('f'), Arg::Flag),
    Spec::new("cached", None, Arg::Required),
    Spec::new("format", Some('c'), Arg::Required),
    Spec::new("printf", None, Arg::Required),
    Spec::new("terse", Some('t'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

const DIAG: Diagnostics<'static> = Diagnostics("stat");

enum Record {
    File(fs::Metadata),
    Volume(bu_sys::FsStatus),
}
impl Record {
    fn read(path: &Path, volume: bool, follow: bool) -> io::Result<Self> {
        if path == Path::new("-") {
            let fd = io::stdin();
            return fs::File::from(fd.as_fd().try_clone_to_owned()?)
                .metadata()
                .map(Self::File);
        }
        if volume {
            bu_sys::statfs(path).map(Self::Volume)
        } else if follow {
            fs::metadata(path).map(Self::File)
        } else {
            fs::symlink_metadata(path).map(Self::File)
        }
    }

    fn layout(&self, terse: bool) -> &'static str {
        match (self,terse){
            (Self::Volume(_),true)=>"%Qn %i %l %t %s %S %b %f %a %c %d",
            (Self::File(_),true)=>"%Qn %s %b %f %u %g %D %i %h %t %T %X %Y %Z %W %o",
            (Self::Volume(_),false)=>"  File: \"%n\"\n    ID: %-8i Namelen: %-7l Type: %T\nBlock size: %-10s Fundamental block size: %S\nBlocks: Total: %-10b Free: %-10f Available: %a\nInodes: Total: %-10c Free: %d",
            (Self::File(m),false) if matches!(m.mode()&0o170000,0o020000|0o060000)=>
                "  File: %N\n  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\nDevice: %Hd,%Ld\tInode: %-10i  Links: %-5h Device type: %Hr,%Lr\nAccess: (%04a/%A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\nAccess: %x\nModify: %y\nChange: %z\n Birth: %w",
            (Self::File(_),false)=>
                "  File: %N\n  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\nDevice: %Hd,%Ld\tInode: %-10i  Links: %h\nAccess: (%04a/%A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\nAccess: %x\nModify: %y\nChange: %z\n Birth: %w",
        }
    }
}

fn volume_type(kind: u64) -> String {
    match kind {
        0x9fa0 => "proc",
        0x1373 => "devfs",
        0x1cd1 => "devpts",
        0x19800202 => "mqueue",
        0x01021994 => "tmpfs",
        0xef53 => "ext2/ext3",
        0x50495045 => "pipefs",
        0x534f434b => "sockfs",
        n if n == u64::from_le_bytes(*b"BREENFSS") => "breenfs",
        _ => return format!("UNKNOWN (0x{kind:x})"),
    }
    .into()
}

fn kind(m: &fs::Metadata) -> &'static str {
    match m.mode() & 0o170000 {
        0o010000 => "fifo",
        0o020000 => "character special file",
        0o040000 => "directory",
        0o060000 => "block special file",
        0o100000 if m.len() == 0 => "regular empty file",
        0o100000 => "regular file",
        0o120000 => "symbolic link",
        0o140000 => "socket",
        _ => "unknown",
    }
}

fn mount_name(path: &Path, link: bool) -> Option<std::ffi::OsString> {
    let physical = if link {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()
            .ok()?
    } else {
        path.canonicalize().ok()?
    };
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        bu_sys::mount_target(&physical).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    bu_sys::mounts()
        .ok()?
        .into_iter()
        .map(|m| m.target)
        .filter(|target| physical.starts_with(target))
        .max_by_key(|target| target.len())
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
use bu_sys::device::{major, minor};
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
fn major(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xfffff000)
}
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
fn minor(dev: u64) -> u64 {
    (dev & 0xff) | ((dev >> 12) & 0xffffff00)
}

struct Field<'a> {
    flags: &'a str,
    width: usize,
    precision: Option<usize>,
    layout: &'a str,
}
impl<'a> Field<'a> {
    fn parse(input: &mut &'a [u8]) -> io::Result<Self> {
        let start = *input;
        fn take<'b>(input: &mut &'b [u8], allowed: &[u8]) -> &'b str {
            let n = input.iter().take_while(|b| allowed.contains(b)).count();
            let (first, rest) = input.split_at(n);
            *input = rest;
            std::str::from_utf8(first).expect("ASCII option")
        }
        fn count(digits: &str) -> io::Result<usize> {
            if digits.is_empty() {
                return Ok(0);
            }
            digits
                .parse()
                .ok()
                .filter(|n| *n <= 1_000_000)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "field too wide"))
        }
        let flags = take(input, b"#0-+ '");
        let width = count(take(input, b"0123456789"))?;
        let precision = if input.first() == Some(&b'.') {
            *input = &input[1..];
            Some(count(take(input, b"0123456789"))?)
        } else {
            None
        };
        let layout = std::str::from_utf8(&start[..start.len() - input.len()]).unwrap();
        Ok(Self {
            flags,
            width,
            precision,
            layout,
        })
    }
    fn number(&self, n: u64, base: char) -> String {
        bu_fmt::number(&format!("%{}{base}", self.layout), &n.to_string())
            .expect("checked numeric field")
    }
    fn write_name(&self, out: &mut impl Write, mut bytes: &[u8]) -> io::Result<()> {
        if let Some(limit) = self.precision {
            bytes = &bytes[..limit.min(bytes.len())];
        }
        let padding = self.width.saturating_sub(bytes.len());
        if !self.flags.contains('-') {
            bu_io::pad(out, b' ', padding)?;
        }
        out.write_all(bytes)?;
        if self.flags.contains('-') {
            bu_io::pad(out, b' ', padding)?;
        }
        Ok(())
    }
    fn text(&self, mut value: String) -> String {
        if let Some(mut limit) = self.precision {
            limit = limit.min(value.len());
            while !value.is_char_boundary(limit) {
                limit -= 1;
            }
            value.truncate(limit);
        }
        self.pad(value, false)
    }
    fn pad(&self, mut value: String, numeric: bool) -> String {
        let n = self.width.saturating_sub(value.len());
        if self.flags.contains('-') {
            value.push_str(&" ".repeat(n));
        } else if numeric && self.flags.contains('0') {
            let offset = usize::from(value.starts_with(['-', '+', ' ']));
            value.insert_str(offset, &"0".repeat(n));
        } else {
            value.insert_str(0, &" ".repeat(n));
        }
        value
    }
    fn time(&self, zone: &Zone, sec: i64, nano: i64, human: bool) -> String {
        if human {
            return self.text(
                Timestamp::new(sec, nano as u32)
                    .and_then(|t| zone.format(t, "%F %T.%N %z"))
                    .unwrap_or_else(|_| sec.to_string()),
            );
        }
        // A bare point requests all nine digits. Drop sub-precision units
        // before taking the magnitude, rounding negative times downward.
        let p = if self.layout.ends_with('.') {
            9
        } else {
            self.precision.unwrap_or_default()
        };
        let nanos = i128::from(sec) * 1_000_000_000 + i128::from(nano);
        let unit = 10i128.pow(9 - p.min(9) as u32);
        let nanos = nanos.div_euclid(unit) * unit;
        let mut value = if nanos < 0 {
            "-"
        } else if self.flags.contains('+') {
            "+"
        } else if self.flags.contains(' ') {
            " "
        } else {
            ""
        }
        .to_owned();
        if p == 0 {
            value.push_str(&sec.unsigned_abs().to_string());
            return self.pad(value, true);
        }
        value.push_str(&(nanos.abs() / 1_000_000_000).to_string());
        value.push('.');
        value.push_str(&format!("{:09}", nanos.abs() % 1_000_000_000)[..p.min(9)]);
        value.push_str(&"0".repeat(p.saturating_sub(9)));
        self.pad(value, true)
    }

    fn volume(&self, s: &bu_sys::FsStatus, code: u8) -> String {
        let value = match code {
            b'a' => s.f_bavail,
            b'b' => s.f_blocks,
            b'c' => s.f_files,
            b'd' => s.f_ffree,
            b'f' => s.f_bfree,
            b'i' => {
                return self.number(
                    u64::from(s.f_fsid[1] as u32) | (u64::from(s.f_fsid[0] as u32) << 32),
                    'x',
                )
            }
            b'l' => s.f_namelen as u64,
            b's' => s.f_bsize as u64,
            b'S' => {
                if s.f_frsize == 0 {
                    s.f_bsize as u64
                } else {
                    s.f_frsize as u64
                }
            }
            b't' => return self.number(s.f_type as u64, 'x'),
            b'T' => return self.text(volume_type(s.f_type as u64)),
            _ => return "?".into(),
        };
        self.number(value, 'u')
    }

    fn file(&self, _path: &Path, m: &fs::Metadata, code: u8, modifier: u8, zone: &Zone) -> String {
        let value = match code {
            b'a' => return self.number(u64::from(m.mode() & 0o7777), 'o'),
            b'A' => return self.text(bu_sys::mode_string(m.mode())),
            b'b' => m.blocks(),
            b'B' => 512,
            b'd' | b'r' => {
                let dev = if code == b'd' { m.dev() } else { m.rdev() };
                match modifier {
                    b'H' => major(dev),
                    b'L' => minor(dev),
                    _ => dev,
                }
            }
            b'D' => return self.number(m.dev(), 'x'),
            b'R' => return self.number(m.rdev(), 'x'),
            b'f' => return self.number(m.mode().into(), 'x'),
            b'F' => return self.text(kind(m).into()),
            b'g' => m.gid().into(),

            b'h' => m.nlink(),
            b'i' => m.ino(),

            b'o' => m.blksize(),
            b's' => m.len(),
            b't' => return self.number(major(m.rdev()), 'x'),
            b'T' => return self.number(minor(m.rdev()), 'x'),
            b'u' => m.uid().into(),

            b'w' | b'W' => {
                let Ok(created) = m.created() else {
                    #[cfg(target_os = "linux")]
                    if let Some((sec, ns)) =
                        bu_sys::birth_time((_path != Path::new("-")).then_some(_path), m)
                    {
                        return self.time(zone, sec, ns, code == b'w');
                    }
                    return if code == b'w' {
                        self.text("-".into())
                    } else {
                        self.time(zone, 0, 0, false)
                    };
                };
                let nanos = match created.duration_since(std::time::UNIX_EPOCH) {
                    Ok(t) => t.as_nanos() as i128,
                    Err(e) => -(e.duration().as_nanos() as i128),
                };
                return self.time(
                    zone,
                    nanos.div_euclid(1_000_000_000) as i64,
                    nanos.rem_euclid(1_000_000_000) as i64,
                    code == b'w',
                );
            }
            b'x' | b'X' => return self.time(zone, m.atime(), m.atime_nsec(), code == b'x'),
            b'y' | b'Y' => return self.time(zone, m.mtime(), m.mtime_nsec(), code == b'y'),
            b'z' | b'Z' => return self.time(zone, m.ctime(), m.ctime_nsec(), code == b'z'),
            _ => return "?".into(),
        };
        self.number(value, 'u')
    }
}

struct Format<'a> {
    custom: Option<&'a [u8]>,
    terse: bool,
    escapes: bool,
    zone: Zone,
    quote: Option<Style>,
}

impl Format<'_> {
    fn render(&self, out: &mut impl Write, path: &Path, record: &Record) -> io::Result<bool> {
        let mut input = self
            .custom
            .unwrap_or_else(|| record.layout(self.terse).as_bytes());
        // A bare %N enables quoting for the entire custom format.
        let quote_names = self.custom.is_some() && input.windows(2).any(|w| w == b"%N");
        let name = path.as_os_str().as_encoded_bytes();
        let mut failed = false;
        while let Some((&byte, tail)) = input.split_first() {
            input = tail;
            if self.escapes && byte == b'\\' {
                if matches!(input.first(), Some(b'u' | b'U' | b'c'))
                    || (input.first() == Some(&b'x')
                        && !input.get(1).is_some_and(u8::is_ascii_hexdigit))
                {
                    DIAG.error(
                        format!("warning: unrecognized escape '\\{}'", char::from(input[0])),
                        0,
                    );
                    continue;
                }
                if !escape::one(out, &mut input, escape::Mode::Format)? {
                    break;
                }
                continue;
            }
            if byte != b'%' {
                out.write_all(&[byte])?;
                continue;
            }
            let field = Field::parse(&mut input)?;
            if (input.first() == Some(&b'I'))
                || (!field.layout.is_empty() && matches!(input.first(), None | Some(b'%')))
            {
                let suffix = input
                    .first()
                    .map_or(String::new(), |&c| char::from(c).to_string());
                DIAG.error(format!("‘%{}{suffix}’: invalid directive", field.layout), 1);
                return Ok(true);
            }
            let modifier = match input {
                [c @ (b'H' | b'L'), b'd' | b'r', ..] | [c @ b'Q', b'n', ..] => {
                    input = &input[1..];
                    *c
                }
                _ => 0,
            };
            let Some((&code, rest)) = input.split_first() else {
                out.write_all(b"%")?;
                break;
            };
            input = rest;
            #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "linux"))]
            if let (b'T', Record::Volume(s)) = (code, record) {
                if let Some(kind) = s.type_name() {
                    // stat calls the Linux overlay mount type overlayfs.
                    #[cfg(target_os = "linux")]
                    let kind = if kind == "overlay" {
                        std::ffi::OsStr::new("overlayfs")
                    } else {
                        kind
                    };
                    field.write_name(out, kind.as_encoded_bytes())?;
                    continue;
                }
            }
            let value = match code {
                b'G' | b'U' | b'm' if matches!(record, Record::File(_)) => {
                    let Record::File(m) = record else {
                        unreachable!()
                    };
                    let text = match code {
                        b'G' => bu_sys::group_name(m.gid()),
                        b'U' => bu_sys::owner_name(m.uid()),
                        _ => mount_name(path, m.is_symlink()),
                    }
                    .unwrap_or_else(|| {
                        if code == b'm' {
                            "?".into()
                        } else {
                            "UNKNOWN".into()
                        }
                    });
                    field.write_name(out, text.as_encoded_bytes())?;
                    continue;
                }
                b'%' => "%".into(),
                b'n' if modifier == 0 => {
                    field.write_name(out, name)?;
                    continue;
                }
                b'n' | b'N' if code == b'n' || matches!(record, Record::File(_)) => {
                    let quote = |bytes: &[u8]| {
                        if self.custom.is_none() || (code == b'N' && !quote_names) {
                            bytes.to_vec()
                        } else if let Some(style) = self.quote {
                            style.quote_bytes(bytes)
                        } else {
                            bu_quote::diagnostic(OsStr::from_bytes(bytes)).into_bytes()
                        }
                    };
                    field.write_name(out, &quote(name))?;
                    if code == b'N' && matches!(record,Record::File(m) if m.is_symlink()) {
                        let target = fs::read_link(path)?;
                        out.write_all(b" -> ")?;
                        field.write_name(out, &quote(target.as_os_str().as_encoded_bytes()))?;
                    }
                    continue;
                }
                b'C' if matches!(record, Record::File(_)) => {
                    DIAG.error(
                        format!(
                            "failed to get security context of {}: No data available",
                            bu_quote::diagnostic(path)
                        ),
                        1,
                    );
                    failed = true;
                    "?".into()
                }
                _ => match record {
                    Record::Volume(s) => field.volume(s, code),
                    Record::File(m) => field.file(path, m, code, modifier, &self.zone),
                },
            };
            out.write_all(value.as_bytes())?;
        }
        if !self.escapes {
            writeln!(out)?;
        }
        Ok(failed)
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return DIAG.usage(e, 1),
    };
    let mut volume = false;
    let mut follow = false;
    let mut format = Format {
        custom: None,
        terse: false,
        escapes: false,
        zone: Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc()),
        quote: std::env::var("QUOTING_STYLE")
            .ok()
            .as_deref()
            .and_then(Style::parse),
    };
    for option in parsed.options {
        let value = option.value.and_then(|s| s.to_str()).unwrap_or_default();
        match option.name {
            "help" => return DIAG.report_help(HELP, 0),
            "version" => return DIAG.report_version(env!("CARGO_PKG_VERSION"), 0),
            "file-system" => volume = true,
            "dereference" => follow = true,
            "format" | "printf" => {
                format.custom = option.value.map(|v| v.as_encoded_bytes());
                format.escapes = option.name == "printf";
            }
            "terse" => format.terse = true,
            "cached" => {
                // Breenix reads coherent local metadata. There is no separate
                // remote attribute cache policy for stat to override.
                if value.is_empty()
                    || !["default", "never", "always"]
                        .iter()
                        .any(|mode| mode.starts_with(value))
                {
                    return DIAG.usage(format!("invalid argument ‘{value}’ for ‘--cached’\nValid arguments are:\n  - ‘default’\n  - ‘never’\n  - ‘always’"),1);
                }
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return DIAG.usage("missing operand", 1);
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for operand in parsed.operands {
            let path = Path::new(operand);
            if volume && path == Path::new("-") {
                DIAG.error(
                    "using '-' to denote standard input does not work in file system mode",
                    1,
                );
                failed = true;
                continue;
            }
            match Record::read(path, volume, follow) {
                Ok(record) => failed |= format.render(out, path, &record)?,
                Err(e) => {
                    let action = if volume {
                        "read file system information for"
                    } else {
                        "statx"
                    };
                    DIAG.error(
                        format!(
                            "cannot {action} {}: {}",
                            bu_quote::diagnostic(path),
                            bu_diag::file_error(&e)
                        ),
                        1,
                    );
                    failed = true;
                }
            }
        }
        Ok(())
    });
    DIAG.finish(result, u8::from(failed))
}

#[test]
fn name_precision_counts_bytes() {
    let mut out = Vec::new();
    Field::parse(&mut b".1n".as_slice())
        .unwrap()
        .write_name(&mut out, "é".as_bytes())
        .unwrap();
    assert_eq!(out, b"\xc3");
}
