use super::BASE64;
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path},
    process::ExitCode,
};

// uudecode(1) EXIT STATUS combines errors across the input operands.
const INVALID: u8 = 2;
const INPUT: u8 = 4;
const OUTPUT: u8 = 8;
type Result<T> = std::result::Result<T, Failure>;
enum Failure {
    Header,
    Short(bool),
    Data,
    Unsafe,
    Read(io::Error),
    Write(io::Error),
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self::Write(e)
    }
}

impl Failure {
    fn report(self, input: &[u8]) -> u8 {
        let mut err = io::stderr().lock();
        let mut fatal = |prefix: &[u8], suffix: &[u8]| {
            let _ = err
                .write_all(b"uudecode fatal error:\n")
                .and_then(|_| err.write_all(prefix))
                .and_then(|_| err.write_all(input))
                .and_then(|_| err.write_all(suffix));
            INVALID
        };
        // Captures flip, short, and unfinished, including the missing newline.
        match self {
            Self::Header => fatal(b"", b": Invalid or missing 'begin' line\n"),
            Self::Short(false) => fatal(b"", b": Short file"),
            Self::Short(true) => fatal(
                b"fserr 2 (No such file or directory) performing '%s: Short file' on ",
                b"\n",
            ),
            Self::Data => {
                let _ = writeln!(err, "uudecode: invalid data line");
                INVALID
            }
            Self::Unsafe => {
                let _ = writeln!(err, "uudecode: unsafe output path");
                OUTPUT
            }
            Self::Read(e) => {
                let _ = err
                    .write_all(b"uudecode: ")
                    .and_then(|_| err.write_all(input))
                    .and_then(|_| writeln!(err, ": {}", bu_diag::file_error(&e)));
                INPUT
            }
            Self::Write(e) => {
                let _ = writeln!(err, "uudecode: {}", bu_diag::file_error(&e));
                OUTPUT
            }
        }
    }
}

pub(super) fn files(mut files: Vec<&OsStr>, output: Option<&OsStr>, ignore: bool) -> ExitCode {
    if files.is_empty() {
        files.push(OsStr::new("-"));
    }
    let limit = std::env::var("BTEST_STEP_LIMIT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let mut steps = 0;
    let mut status = 0;
    for file in files {
        let input: io::Result<Box<dyn BufRead>> = if file == "-" {
            bu_sys::stdin().map(|s| Box::new(s) as _)
        } else {
            File::open(file).map(|f| Box::new(BufReader::new(f)) as _)
        };
        let result = input.map_err(Failure::Read).and_then(|input| {
            Stream {
                input,
                steps: &mut steps,
                limit: limit.unwrap_or(u64::MAX),
            }
            .decode(output, ignore)
        });
        if let Err(e) = result {
            status |= e.report(if file == "-" {
                b"standard input"
            } else {
                file.as_bytes()
            });
        }
        if limit.is_some_and(|l| steps > l) {
            break;
        }
    }
    if limit.is_some() {
        let _ = writeln!(io::stderr(), "BTEST_STEPS={steps}");
    }
    status.into()
}

struct Stream<'a> {
    input: Box<dyn BufRead>,
    steps: &'a mut u64,
    limit: u64,
}

#[derive(PartialEq)]
enum Part {
    Eof,
    More,
    End,
}

impl Stream<'_> {
    fn part(&mut self, row: &mut Vec<u8>) -> Result<Part> {
        // Charge each input byte, including ignored mail text and delimiters.
        const CHUNK: u64 = 8192;
        row.clear();
        let budget = self.limit.saturating_sub(*self.steps);
        let n = (&mut self.input)
            .take(CHUNK.min(budget.saturating_add(1)))
            .read_until(b'\n', row)
            .map_err(Failure::Read)? as u64;
        *self.steps = self.steps.saturating_add(n);
        if n > budget {
            return Err(Failure::Data);
        }
        if n == 0 {
            return Ok(Part::Eof);
        }
        if row.last() == Some(&b'\n') {
            row.pop();
        } else if n == CHUNK {
            return Ok(Part::More);
        }
        if row.last() == Some(&b'\r') {
            row.pop();
        }
        Ok(Part::End)
    }

    fn decode(&mut self, output: Option<&OsStr>, ignore: bool) -> Result<()> {
        let mut row = Vec::new();
        let mut continuation = false;
        loop {
            let part = self.part(&mut row)?;
            if part == Part::Eof {
                return Err(Failure::Header);
            }
            // A header can only start at the beginning of a physical line.
            let at_start = !continuation;
            continuation = part == Part::More;
            if !at_start {
                continue;
            }
            let Some((kind, rest)) = split(&row, b' ') else {
                continue;
            };
            let encoded = kind.ends_with(b"-encoded");
            let mime = match kind.strip_suffix(b"-encoded").unwrap_or(kind) {
                b"begin" => false,
                b"begin-base64" => true,
                _ => continue,
            };
            if continuation {
                return Err(Failure::Header);
            }
            let (octal, name) = split(rest, b' ').ok_or(Failure::Header)?;
            let mode = std::str::from_utf8(octal)
                .ok()
                .and_then(|s| u32::from_str_radix(s, 8).ok())
                .ok_or(Failure::Header)?;
            let decoded;
            let path = if let Some(path) = output {
                path
            } else if encoded {
                decoded = base64(name)?;
                OsStr::from_bytes(&decoded)
            } else {
                OsStr::from_bytes(name)
            };
            if path == "-" || path == "/dev/stdout" {
                let mut out = BufWriter::new(bu_sys::Stdout);
                let result = self.body(&mut out, mime);
                out.flush()?;
                return result;
            }
            if output.is_some() && path == "/dev/stderr" {
                return self.body(&mut bu_sys::stderr()?, mime);
            }
            return destination(Path::new(path), output.is_some(), mode, ignore, |out| {
                self.body(out, mime)
            });
        }
    }

    fn body(&mut self, out: &mut impl Write, mime: bool) -> Result<()> {
        let mut row = Vec::new();
        let mut padded = false;
        let mut pending = Vec::new();
        let mut continuation = false;
        loop {
            let part = self.part(&mut row)?;
            if part == Part::Eof {
                return Err(Failure::Short(mime));
            }
            if mime {
                if !continuation && row == b"====" {
                    return Ok(());
                }
                continuation = part == Part::More;
                pending.extend(row.iter().copied().filter(|b| !b.is_ascii_whitespace()));
                if padded && !pending.is_empty() {
                    return Err(Failure::Data);
                }
                // Carry at most three symbols across a chunk boundary.
                let complete = pending.len() / 4 * 4;
                if !continuation && complete != pending.len() {
                    return Err(Failure::Data);
                }
                if complete != 0 {
                    padded = pending[complete - 1] == b'=';
                    out.write_all(&base64(&pending[..complete])?)?;
                    pending.drain(..complete);
                }
            } else {
                if part == Part::More {
                    return Err(Failure::Data);
                }
                let (&length, data) = row.split_first().ok_or(Failure::Data)?;
                let n = historical(length)? as usize;
                if n == 0 {
                    if self.part(&mut row)? != Part::End || row != b"end" {
                        return Err(Failure::Short(false));
                    }
                    return Ok(());
                }
                // POSIX uuencode STDOUT, at most 45 bytes per historical line.
                if n > 45 || data.len() != 4 * n.div_ceil(3) {
                    return Err(Failure::Data);
                }
                for (i, q) in data.chunks_exact(4).enumerate() {
                    let bytes = unpack(
                        historical(q[0])?,
                        historical(q[1])?,
                        historical(q[2])?,
                        historical(q[3])?,
                    );
                    out.write_all(&bytes[..3.min(n - 3 * i)])?;
                }
            }
        }
    }
}

fn split(bytes: &[u8], sep: u8) -> Option<(&[u8], &[u8])> {
    let i = bytes.iter().position(|&b| b == sep)?;
    Some((&bytes[..i], &bytes[i + 1..]))
}

fn historical(b: u8) -> Result<u8> {
    match b {
        b' '..=b'_' => Ok(b - b' '),
        0x60 => Ok(0), // Grave accent, as in the historical capture.
        _ => Err(Failure::Data),
    }
}

fn unpack(a: u8, b: u8, c: u8, d: u8) -> [u8; 3] {
    [a << 2 | b >> 4, b << 4 | c >> 2, c << 6 | d]
}

// RFC 4648 §§3 and 4. Padding is confined to the final quartet.
fn base64(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() % 4 != 0 {
        return Err(Failure::Data);
    }
    let mut result = Vec::with_capacity(data.len() / 4 * 3);
    for (i, q) in data.chunks_exact(4).enumerate() {
        let pad = if (i + 1) * 4 != data.len() {
            0
        } else if q.ends_with(b"==") {
            2
        } else if q.ends_with(b"=") {
            1
        } else {
            0
        };
        let mut v = [0; 4];
        for (slot, &b) in v.iter_mut().zip(&q[..4 - pad]) {
            *slot = BASE64.iter().position(|&c| c == b).ok_or(Failure::Data)? as u8;
        }
        result.extend_from_slice(&unpack(v[0], v[1], v[2], v[3])[..3 - pad]);
    }
    Ok(result)
}

// Pin each parent before looking up its child. The command is single-threaded.
// Only an explicit -o may select a directory outside the working directory.
fn destination(
    path: &Path,
    explicit: bool,
    mode: u32,
    ignore: bool,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    let leaf = path.file_name().ok_or(Failure::Unsafe)?;
    if path.as_os_str().as_bytes().ends_with(b"/") || leaf.as_bytes().contains(&0) {
        return Err(Failure::Unsafe);
    }
    // Only the caller can select a device or pipe. Never rename over it
    // or apply the attachment's permissions to it.
    if explicit && fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        let mut out = BufWriter::new(OpenOptions::new().write(true).open(path)?);
        write(&mut out)?;
        out.flush()?;
        return Ok(());
    }
    let mut parent = None;
    for part in path.parent().ok_or(Failure::Unsafe)?.components() {
        if part == Component::CurDir {
            continue;
        }
        if !explicit && !matches!(part, Component::Normal(_)) {
            return Err(Failure::Unsafe);
        }
        let entry = bu_sys::Entry {
            parent: parent.as_ref(),
            name: Path::new(part.as_os_str()),
        };
        let dir = if explicit {
            entry.pin_directory()
        } else {
            entry.pin_directory_nofollow()
        };
        parent = Some(dir.map_err(|_| Failure::Unsafe)?);
    }
    let saved = if let Some(parent) = parent {
        let saved = bu_sys::Entry {
            parent: None,
            name: Path::new("."),
        }
        .pin_directory()?;
        bu_sys::change_directory(parent.as_fd())?;
        Some(saved)
    } else {
        None
    };
    let result = publish(Path::new(leaf), mode, ignore, write);
    if let Some(saved) = saved {
        bu_sys::change_directory(saved.as_fd())?;
    }
    result
}

fn publish(
    leaf: &Path,
    mode: u32,
    ignore: bool,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
) -> Result<()> {
    // To avoid writing through links, publish a new regular inode only after
    // the complete trailer, so an invalid stream leaves an old file intact.
    match fs::symlink_metadata(leaf) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(Failure::Unsafe);
            }
            if !(bu_sys::Entry {
                parent: None,
                name: leaf,
            })
            .is_writable()
            {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let temp = format!(".uudecode-{}", std::process::id());
    if leaf == Path::new(&temp) {
        return Err(Failure::Unsafe);
    }
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        let mut out = BufWriter::new(file);
        write(&mut out)?;
        out.flush()?;
        // POSIX file access permissions only. Drop the special mode bits.
        if let Err(e) = out
            .get_ref()
            .set_permissions(Permissions::from_mode(mode & 0o777))
        {
            if !ignore {
                return Err(e.into());
            }
            let _ = writeln!(io::stderr(), "uudecode: {}", bu_diag::file_error(&e));
        }
        fs::rename(&temp, leaf)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwrapped_mime_carries_partial_quartets_and_counts_whitespace() {
        let data = format!(" {}YQ==\r\n====\r\n", "YWJj".repeat(3000));
        let limit = data.len() as u64;
        let mut steps = 0;
        let mut stream = Stream {
            input: Box::new(io::Cursor::new(data)),
            steps: &mut steps,
            limit,
        };
        let mut bytes = Vec::new();
        assert!(stream.body(&mut bytes, true).is_ok());
        assert_eq!(bytes, [b"abc".repeat(3000), vec![b'a']].concat());
        assert_eq!(steps, limit);
    }
}
