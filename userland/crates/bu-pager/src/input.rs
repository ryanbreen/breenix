//! less(1) INPUT PREPROCESSOR. Keep the file name out of shell source:
//! substitute a quoted positional parameter and pass the original bytes as argv.
use super::options::{Options, Processing};
use std::os::unix::fs::MetadataExt;
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    process::{Child, Command, Stdio},
};

fn command(template: &[u8]) -> io::Result<OsString> {
    let mut script = Vec::new();
    let mut rest = template;
    let mut used = false;
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b != b'%' {
            script.push(b);
            continue;
        }
        match rest.split_first() {
            Some((b'%', more)) => {
                script.push(b'%');
                rest = more;
            }
            Some((b's', more)) if !used => {
                script.extend_from_slice(b"\"$1\"");
                used = true;
                rest = more;
            }
            _ => return Err(io::Error::other("invalid substitution in LESSOPEN")),
        }
    }
    if !used {
        return Err(io::Error::other("LESSOPEN needs %s"));
    }
    Ok(OsString::from_vec(script))
}

/// The preprocessor wrote no data and opening the file itself failed.
#[derive(Debug)]
pub(crate) struct Fallback(pub io::Error);
impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Fallback {}

pub(crate) struct InputFile {
    file: File,
    child: Option<Child>,
    fallback: Option<(OsString, bool)>,
}

impl Drop for InputFile {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // A preprocessor can be an unbounded producer. Reap only our child.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl InputFile {
    pub fn special(&self) -> io::Result<bool> {
        Ok(self.child.is_none() && !self.file.metadata()?.is_file())
    }
    fn plain(name: &OsStr) -> io::Result<Self> {
        let file = if name == "-" {
            File::from(io::stdin().as_fd().try_clone_to_owned()?)
        } else {
            File::open(name)?
        };
        // A read-only open can succeed on a directory. Reject it while the
        // caller can still skip this operand in either output path.
        if file.metadata()?.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }
        Ok(Self {
            file,
            child: None,
            fallback: None,
        })
    }

    pub fn open(name: &OsStr, opt: &Options) -> io::Result<Self> {
        let spec = opt
            .keys
            .vars
            .get(b"LESSOPEN".as_slice())
            .cloned()
            .map(OsString::from_vec)
            .or_else(|| env::var_os("LESSOPEN"))
            .unwrap_or_default();
        if opt.more || opt.no_open || spec.is_empty() || opt.secure {
            return Self::plain(name);
        }
        let mut template = spec.as_bytes();
        let pipe = template.starts_with(b"|");
        let double = template.starts_with(b"||");
        template = &template[usize::from(pipe) + usize::from(double)..];
        if let Some(t) = template.strip_prefix(b"-") {
            template = t;
        } else if name == "-" {
            return Self::plain(name);
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(command(template)?)
            .arg("lessopen")
            .arg(name);
        if pipe {
            let mut child = cmd.stdout(Stdio::piped()).spawn()?;
            let fd: OwnedFd = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing preprocessor output"))?
                .into();
            return Ok(Self {
                file: File::from(fd),
                child: Some(child),
                fallback: Some((name.to_owned(), double)),
            });
        }
        let output = cmd.stdin(Stdio::inherit()).output()?.stdout;
        let replacement = output.split(|&b| b == b'\n').next().unwrap_or_default();
        Self::plain(if replacement.is_empty() {
            name
        } else {
            OsStr::from_bytes(replacement)
        })
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(buf)?;
        if let Some((name, double)) = self.fallback.take() {
            if count == 0 {
                let success = self
                    .child
                    .take()
                    .ok_or_else(|| io::Error::other("missing preprocessor"))?
                    .wait()?
                    .success();
                if !(double && success) {
                    *self =
                        Self::plain(&name).map_err(|e| io::Error::new(e.kind(), Fallback(e)))?;
                    return self.file.read(buf);
                }
            }
        }
        Ok(count)
    }

    pub fn copy(&mut self, out: &mut impl Write) -> io::Result<()> {
        let mut buf = vec![0; BLOCK];
        loop {
            let n = self.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            out.write_all(&buf[..n])?;
        }
    }
}

// Local I/O policy: index newline positions relative to 16 KiB blocks.
// Cache the active block for a file. Retain pipe data for backward paging.
const BLOCK: usize = 16 * 1024;

pub(crate) struct Source {
    input: InputFile,
    data: Vec<u8>,
    base: usize,
    origin: usize,
    block_size: usize,
    pipe_limit: usize,
    discarded: usize,
    trim_cr: bool,
    pub total: Option<usize>,
    index: BTreeMap<usize, Vec<u16>>,
    pub len: usize,
    pub pipe: bool,
    pub eof: bool,
}

impl Source {
    pub fn new(mut input: InputFile, opt: &Options) -> io::Result<Self> {
        let meta = input.file.metadata()?;
        // procfs files can report size 0 and still supply data on read.
        let pipe = !meta.is_file() || meta.len() == 0;
        let origin = if pipe {
            0
        } else {
            input.file.stream_position()? as usize
        };
        Ok(Self {
            input,
            origin,
            block_size: BLOCK.min(opt.buffers),
            pipe_limit: if opt.bounded { opt.buffers } else { usize::MAX },
            discarded: 0,
            trim_cr: opt.cr.unwrap_or(opt.special) == Processing::Normal,
            total: None,
            data: Vec::new(),
            base: usize::MAX,
            index: BTreeMap::new(),
            len: if pipe {
                0
            } else {
                (meta.len() as usize).saturating_sub(origin)
            },
            pipe,
            eof: !pipe,
        })
    }

    pub fn rotated(&self, name: &OsStr) -> bool {
        if name == "-" || self.input.child.is_some() {
            return false;
        }
        match (self.input.file.metadata(), std::fs::metadata(name)) {
            (Ok(old), Ok(new)) => old.ino() != new.ino() || old.dev() != new.dev(),
            _ => false,
        }
    }

    pub fn line(&mut self, mut at: usize, count: usize) -> io::Result<usize> {
        for _ in 0..count {
            if at >= self.len {
                break;
            }
            at = self.next(at, false)?;
        }
        Ok(at)
    }

    pub fn count_lines(&mut self) -> io::Result<()> {
        if self.total.is_none() && self.eof {
            let mut count = 0;
            for base in (0..self.len).step_by(self.block_size) {
                count += self.offsets(base)?.len();
            }
            if self.len > 0
                && self
                    .block((self.len - 1) / self.block_size * self.block_size)?
                    .last()
                    != Some(&b'\n')
            {
                count += 1
            }
            self.total = Some(count);
        }
        Ok(())
    }

    /// Read at most one available block per event turn. A slow writer
    /// cannot delay terminal input, and EOF is distinct from no data yet.
    pub fn update(&mut self) -> io::Result<bool> {
        // An empty regular file initially looks like a size-less proc file.
        // Once it grows, switch back to indexed reads without losing data.
        if self.pipe && self.eof && self.len == 0 {
            let meta = self.input.file.metadata()?;
            if meta.is_file() && meta.len() > 0 {
                self.pipe = false;
            }
        }
        if !self.pipe {
            let len = (self.input.file.metadata()?.len() as usize).saturating_sub(self.origin);
            if self.len == len {
                return Ok(false);
            }
            if len < self.len {
                self.index.clear();
            } else {
                self.index
                    .remove(&(self.len / self.block_size * self.block_size));
            }
            self.base = usize::MAX;
            self.len = len;
            self.total = None;
            return Ok(true);
        }
        if self.eof {
            return Ok(false);
        }
        if !bu_sys::screen::pager_ready(self.input.file.as_fd())? {
            return Ok(false);
        }
        let mut buf = [0; BLOCK];
        let n = self.input.read(&mut buf[..self.block_size])?;
        self.eof = n == 0;
        self.index
            .remove(&(self.len / self.block_size * self.block_size));
        self.data.extend_from_slice(&buf[..n]);
        self.len += n;
        if self.data.len() > self.pipe_limit {
            // Evict whole blocks. Preserve logical offsets for backward
            // navigation and use the less(1) -B placeholder for lost data.
            let drop =
                (self.data.len() - self.pipe_limit).div_ceil(self.block_size) * self.block_size;
            self.data.drain(..drop);
            self.discarded += drop;
            self.index.retain(|&base, _| base >= self.discarded);
        }
        Ok(true)
    }

    fn block(&mut self, base: usize) -> io::Result<&[u8]> {
        let size = (self.len - base).min(self.block_size);
        if self.pipe {
            if base < self.discarded {
                return Ok(&[b'?'; BLOCK][..size]);
            }
            let offset = base - self.discarded;
            return Ok(&self.data[offset..offset + size]);
        }
        if self.base != base {
            self.input
                .file
                .seek(SeekFrom::Start((self.origin + base) as u64))?;
            self.data.resize(size, 0);
            self.input.file.read_exact(&mut self.data)?;
            self.base = base;
        }
        Ok(&self.data)
    }

    fn offsets(&mut self, base: usize) -> io::Result<&[u16]> {
        if !self.index.contains_key(&base) {
            let offsets = self
                .block(base)?
                .iter()
                .enumerate()
                .filter_map(|(i, &b)| (b == b'\n').then_some(i as u16))
                .collect();
            self.index.insert(base, offsets);
        }
        Ok(&self.index[&base])
    }

    // Limit a display fragment even when a sparse hole contains no LF.
    // Searching and skipping a chopped line request its full extent.
    pub fn next(&mut self, start: usize, bounded: bool) -> io::Result<usize> {
        let stop = if bounded {
            self.len.min(start.saturating_add(2 * BLOCK))
        } else {
            self.len
        };
        let mut pos = start;
        while pos < stop {
            let base = pos / self.block_size * self.block_size;
            let nl = self.offsets(base)?;
            if let Some(&i) = nl.get(nl.partition_point(|&i| base + (i as usize) < pos)) {
                return Ok(stop.min(base + i as usize + 1));
            }
            pos = base + self.block_size;
        }
        Ok(stop)
    }

    pub fn prev(&mut self, end: usize, bounded: bool) -> io::Result<usize> {
        let stop = if bounded {
            end.saturating_sub(2 * BLOCK)
        } else {
            0
        };
        let mut pos = end.saturating_sub(1);
        while pos > stop {
            let base = (pos - 1) / self.block_size * self.block_size;
            let nl = self.offsets(base)?;
            let n = nl.partition_point(|&i| base + (i as usize) < pos);
            if n > 0 {
                return Ok(stop.max(base + nl[n - 1] as usize + 1));
            }
            pos = base;
        }
        Ok(stop)
    }

    pub fn blank_before(&mut self, start: usize) -> io::Result<bool> {
        if start == 0 {
            return Ok(false);
        }
        let previous = self.prev(start, true)?;
        Ok(self.text(previous, start)?.is_empty())
    }

    // Avoid reading unvisited blocks to decorate a jump. A missing
    // absolute number is shown as '?' until that prefix has been indexed.
    pub fn number(&mut self, start: usize) -> io::Result<Option<usize>> {
        let mut n = 1;
        for base in (0..start).step_by(self.block_size) {
            if !self.pipe && base + self.block_size <= start && !self.index.contains_key(&base) {
                return Ok(None);
            }
            n += self
                .offsets(base)?
                .partition_point(|&i| base + (i as usize) < start);
        }
        Ok(Some(n))
    }

    pub fn text(&mut self, mut start: usize, end: usize) -> io::Result<Vec<u8>> {
        let mut text = Vec::new();
        while start < end {
            let base = start / self.block_size * self.block_size;
            let block = self.block(base)?;
            let stop = (end - base).min(block.len());
            text.extend_from_slice(&block[start - base..stop]);
            start = base + stop;
        }
        if text.last() == Some(&b'\n') {
            text.pop();
            if self.trim_cr && text.last() == Some(&b'\r') {
                text.pop();
            }
        }
        Ok(text)
    }
}
