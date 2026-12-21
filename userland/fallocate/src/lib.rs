//! util-linux fallocate(1). Keep the allocation operation on the opened inode.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    process::ExitCode,
};

const KEEP: u32 = 1;
const PUNCH: u32 = 2;
const COLLAPSE: u32 = 8;
const ZERO: u32 = 16;
const INSERT: u32 = 32;

fn allocate(file: &File, mode: u32, start: u64, len: u64) -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::{error::Error, fs, Fd};
        fs::fallocate(
            Fd::from_raw(file.as_raw_fd() as u64),
            mode,
            start as i64,
            len as i64,
        )
        .map_err(|Error::Os(errno)| io::Error::from_raw_os_error(errno as i32))
    }
    #[cfg(target_os = "linux")]
    {
        bu_sys::fallocate(file, mode, start, len)
    }
    #[cfg(not(any(target_os = "breenix", target_os = "linux")))]
    {
        let _ = (file, mode, start, len);
        Err(io::Error::other("requires fallocate(2)"))
    }
}

// Compute in integers so suffix scaling cannot round an offset into adjacent data.
fn size(bytes: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(bytes).ok()?.trim_start();
    let s = s.strip_prefix('+').unwrap_or(s);
    let end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (n, suffix) = s.split_at(end);
    let (whole, part) = n.split_once('.').unwrap_or((n, ""));
    let scale = if suffix.is_empty() {
        1
    } else {
        let mut chars = suffix.chars();
        let power = "KMGTPEZY".find(chars.next()?.to_ascii_uppercase())? + 1;
        let base: u128 = match chars.as_str() {
            "" | "iB" => 1024,
            "B" => 1000,
            _ => return None,
        };
        base.pow(power as u32)
    };
    let mut value = whole.parse::<u128>().ok()?.checked_mul(scale)?;
    if !part.is_empty() {
        if suffix.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let divisor = 10u128.checked_pow(part.len() as u32)?;
        value = value.checked_add(part.parse::<u128>().ok()?.checked_mul(scale)? / divisor)?;
    }
    (value <= i64::MAX as u128).then_some(value as u64)
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
use bu_sys::seek_extent;

#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn seek_extent(_: &File, _: u64, _: bool) -> io::Result<Option<u64>> {
    Err(io::ErrorKind::Unsupported.into())
}

// Only complete filesystem blocks wholly inside the selected range can be freed.
fn dig(
    input: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    block: u64,
    mut extent: impl FnMut(u64, bool) -> io::Result<Option<u64>>,
    mut punch: impl FnMut(u64, u64) -> io::Result<()>,
) -> io::Result<()> {
    if !(1..=1 << 20).contains(&block) {
        return Err(io::Error::other("unsupported filesystem block size"));
    }
    let mut pos = start.div_ceil(block) * block;
    let end = end / block * block;
    if pos >= end {
        return Ok(());
    }
    let mut data = vec![0; block as usize];
    while pos < end {
        let limit = match extent(pos, false) {
            Ok(None) => break,
            Ok(Some(start)) => {
                if start >= end {
                    break;
                }
                let hole = extent(start, true)?.ok_or_else(|| io::Error::other("missing hole"))?;
                if start < pos || hole <= start {
                    return Err(io::Error::other("invalid file extent"));
                }
                pos = start / block * block;
                end.min(hole.div_ceil(block) * block)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) =>
            {
                end
            }
            Err(e) => return Err(e),
        };
        // Both extent queries move the descriptor. Read whole blocks even
        // when a filesystem reports a boundary inside one.
        input.seek(SeekFrom::Start(pos))?;
        let mut run = pos;
        while pos < limit {
            input.read_exact(&mut data)?;
            if data.iter().any(|&b| b != 0) {
                if pos > run {
                    punch(run, pos - run)?;
                }
                run = pos + block;
            }
            pos += block;
        }
        if pos > run {
            punch(run, pos - run)?;
        }
    }
    Ok(())
}

fn run(parsed: Parsed) -> io::Result<ExitCode> {
    let bad = |s: &'static str| io::Error::other(s);
    let (mut offset, mut length, mut keep, mut action) = (0, None, false, None);
    for o in parsed.options {
        let number = || size(o.value?.as_encoded_bytes());
        match o.name {
            "offset" => offset = number().ok_or_else(|| bad("invalid offset value specified"))?,
            "length" => {
                length = Some(
                    number()
                        .filter(|&n| n > 0)
                        .ok_or_else(|| bad("invalid length value specified"))?,
                )
            }
            "keep-size" => keep = true,
            name => {
                if action.replace(name).is_some_and(|old| old != name) {
                    return Err(bad("conflicting range operations"));
                }
            }
        }
    }
    let digging = action == Some("dig-holes");
    let mode = match action {
        Some("collapse-range" | "insert-range") if keep => {
            return Err(bad("cannot keep file size when moving a range"))
        }
        Some("collapse-range") => COLLAPSE,
        Some("insert-range") => INSERT,
        Some("zero-range") => ZERO,
        Some("dig-holes" | "punch-hole") => PUNCH | KEEP,
        _ => 0,
    } | u32::from(keep);
    let end = match length {
        Some(n) => offset
            .checked_add(n)
            .filter(|&e| e <= i64::MAX as u64)
            .ok_or_else(|| bad("range exceeds file offset limit"))?,
        None if digging => i64::MAX as u64,
        None => return Err(bad("no length argument specified")),
    };
    let [path] = parsed.operands.as_slice() else {
        return Err(bad("expected one file name"));
    };
    let file = match File::options()
        .read(digging)
        .write(true)
        .create(action.is_none() || action == Some("zero-range"))
        .truncate(false)
        .open(path)
    {
        Ok(file) => file,
        Err(e) => {
            let mut err = io::stderr().lock();
            err.write_all(b"fallocate: cannot open ")?;
            err.write_all(path.as_encoded_bytes())?;
            writeln!(err, ": {}", bu_diag::file_error(&e))?;
            return Ok(ExitCode::FAILURE);
        }
    };
    let apply = |at, n| {
        allocate(&file, mode, at, n)
            .map_err(|e| io::Error::other(format!("fallocate failed: {}", bu_diag::file_error(&e))))
    };
    if digging {
        let meta = file.metadata()?;
        dig(
            &mut &file,
            offset,
            end.min(meta.len()),
            meta.blksize(),
            |at, hole| seek_extent(&file, at, hole),
            apply,
        )
    } else {
        apply(offset, end - offset)
    }?;
    Ok(ExitCode::SUCCESS)
}

const HELP: &str = "Usage: fallocate [OPTIONS] -l LENGTH FILE
       fallocate -d [-o OFFSET] [-l LENGTH] FILE
Reserve space, or select one operation on a byte range.
  -l, --length N       Range size (K and KiB multiply by 1024, KB by 1000)
  -o, --offset N       Start at byte N (default 0)
  -n, --keep-size      Leave the file length unchanged
  -d, --dig-holes      Free whole blocks containing only zeros
  -p, --punch-hole     Discard data without shortening the file
  -z, --zero-range     Reserve space and clear the range
  -c, --collapse-range Remove the range and shift the tail left
  -i, --insert-range   Move the tail right to make a hole
  -h, --help           Show usage
  -V, --version        Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("length", Some('l'), Arg::Required),
    Spec::new("offset", Some('o'), Arg::Required),
    Spec::new("keep-size", Some('n'), Arg::Flag),
    Spec::new("punch-hole", Some('p'), Arg::Flag),
    Spec::new("dig-holes", Some('d'), Arg::Flag),
    Spec::new("zero-range", Some('z'), Arg::Flag),
    Spec::new("collapse-range", Some('c'), Arg::Flag),
    Spec::new("insert-range", Some('i'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("fallocate");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(code) => code,
        Err(e) => diag.error(e, 1),
    }
}
#[cfg(test)]
mod tests;
