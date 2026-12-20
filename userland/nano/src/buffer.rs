use super::*;
use std::ops::Range;

pub(super) struct Change {
    start: usize,
    before: Vec<u8>,
    after: Vec<u8>,
    cursor: usize,
}
/// How a save reached the disk.
pub(super) enum Saved {
    /// A synced file beside the target replaced it.
    Replaced,
    /// A synced copy was made elsewhere, then the file was written in place.
    InPlace,
}
/// An in-place write failed after its copy was complete; the copy is kept.
#[derive(Debug)]
pub(super) struct Kept {
    pub error: io::Error,
    pub copy: PathBuf,
}
impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}
impl std::error::Error for Kept {}
/// Write `bytes` beside `target` and rename it over the target. An `Ok`
/// without a file means the directory refused the file, or the owner of an
/// existing target could not be restored, and the target is unchanged.
fn rename_into(
    target: &Path,
    bytes: &[u8],
    meta: Option<&fs::Metadata>,
) -> io::Result<Option<fs::File>> {
    use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt};
    let refused = |e: &io::Error| meta.is_some() && e.kind() == io::ErrorKind::PermissionDenied;
    let mut name = target.as_os_str().to_owned();
    name.push(format!(".nano-write-{}", std::process::id()));
    let tmp = PathBuf::from(name);
    let mut file = match fs::File::options()
        .write(true)
        .create_new(true)
        .mode(if meta.is_some() { 0o600 } else { 0o666 })
        .open(&tmp)
    {
        Ok(file) => file,
        Err(e) if refused(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut owner_refused = false;
    let result = (|| {
        file.write_all(bytes)?;
        if let Some(m) = meta {
            let current = file.metadata()?;
            if (m.uid(), m.gid()) != (current.uid(), current.gid()) {
                if let Err(e) = fchown(&file, Some(m.uid()), Some(m.gid())) {
                    owner_refused = refused(&e);
                    return Err(e);
                }
            }
            file.set_permissions(m.permissions())?;
        }
        file.sync_all()?;
        if meta.is_some() {
            fs::rename(&tmp, target)
        } else {
            fs::hard_link(&tmp, target)
        }
    })();
    if result.is_err() || meta.is_none() {
        let _ = fs::remove_file(tmp);
    }
    match result {
        Ok(()) => Ok(Some(file)),
        Err(_) if owner_refused => Ok(None),
        Err(e) => Err(e),
    }
}
/// The in-place step of a save: write `bytes` over `out`, cut it to their
/// length, and sync it.
pub(super) fn overwrite(out: &mut fs::File, bytes: &[u8]) -> io::Result<()> {
    out.write_all(bytes)?;
    out.set_len(bytes.len() as u64)?;
    out.sync_all()
}
/// Overwrite `target` in place with `overwrite`, which keeps its owner, mode,
/// and links. The new text is written and synced to a private copy under
/// `copies` first, so the target is overwritten only once the text exists in
/// full elsewhere. The copy is removed only after `overwrite` has written and
/// synced the target. If the target cannot be opened, or `overwrite` fails,
/// the copy is kept and named in `Kept`; if the process dies inside
/// `overwrite`, the copy stays on disk.
pub(super) fn write_in_place(
    target: &Path,
    bytes: &[u8],
    copies: &Path,
    overwrite: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut made = None;
    for i in 0..1000 {
        let path = copies.join(format!("nano-copy-{}-{i}", std::process::id()));
        match fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => {
                made = Some((path, file));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (copy, mut file) = made.ok_or(io::ErrorKind::AlreadyExists)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&copy);
        return Err(e);
    }
    let mut out = match fs::File::options().write(true).open(target) {
        Ok(out) => out,
        Err(error) => return Err(io::Error::new(error.kind(), Kept { error, copy })),
    };
    match overwrite(&mut out, bytes) {
        Ok(()) => {
            let _ = fs::remove_file(&copy);
            Ok(out)
        }
        Err(error) => Err(io::Error::new(error.kind(), Kept { error, copy })),
    }
}
#[derive(Default)]
pub(super) struct Buffer {
    pub disk: Option<fs::Metadata>,
    pub data: Vec<u8>,
    pub pos: usize,
    pub path: PathBuf,
    pub mark: Option<usize>,
    pub dos: bool,
    pub saved: Option<usize>,
    pub top: usize,
    pub undo: Vec<Change>,
    pub redo: Vec<Change>,
}
impl Buffer {
    pub fn open(path: PathBuf, o: &Config) -> io::Result<Self> {
        let mut disk = None;
        let mut data = if path.as_os_str() == "-" && !o.restricted {
            let mut bytes = vec![];
            io::stdin().read_to_end(&mut bytes)?;
            bytes
        } else if path.as_os_str().is_empty() {
            vec![]
        } else {
            match fs::File::open(&path) {
                Ok(mut f) => {
                    disk = Some(f.metadata()?);
                    let mut v = Vec::new();
                    f.read_to_end(&mut v)?;
                    v
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e),
            }
        };
        let dos = !o.raw
            && data
                .split_inclusive(|&c| c == 10)
                .filter(|l| l.ends_with(b"\n"))
                .all(|l| l.ends_with(b"\r\n"))
            && data.contains(&10);
        if !o.raw {
            let mut write = 0;
            for i in 0..data.len() {
                if data.get(i..i + 2) != Some(b"\r\n") {
                    data[write] = data[i];
                    write += 1;
                }
            }
            data.truncate(write);
        }
        Ok(Self {
            disk,
            data,
            dos,
            saved: Some(0),
            path: if path.as_os_str() == "-" && !o.restricted {
                PathBuf::new()
            } else {
                path
            },
            ..Self::default()
        })
    }
    pub fn dirty(&self) -> bool {
        self.saved != Some(self.undo.len())
    }
    fn encoded(&self, o: &Config) -> Vec<u8> {
        let mut bytes = Vec::new();
        for &c in &self.data {
            if self.dos && !o.unix && c == 10 {
                bytes.push(13)
            }
            bytes.push(c)
        }
        if !o.noeol && !bytes.is_empty() && !bytes.ends_with(b"\n") {
            if self.dos && !o.unix {
                bytes.push(13)
            }
            bytes.push(10)
        }
        bytes
    }
    pub fn recover(&self, o: &Config) -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut base = self.path.as_os_str().to_owned();
        if base.is_empty() {
            base.push("nano")
        }
        base.push(".save");
        for i in 0..1000 {
            let mut path = base.clone();
            if i > 0 {
                path.push(format!(".{i}"))
            }
            match fs::File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(mut file) => {
                    file.write_all(&self.encoded(o))?;
                    return file.sync_all();
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
    pub fn changed(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let stamp = |m: &fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        self.path == path
            && self.disk.as_ref().map(stamp) != fs::metadata(path).ok().as_ref().map(stamp)
    }
    pub fn save(&mut self, path: &Path, o: &Config) -> io::Result<Saved> {
        self.save_by(path, o, bu_sys::user_ids().1, &env::temp_dir())
    }
    /// Save as the account `euid`, making any in-place copy under `copies`.
    pub(super) fn save_by(
        &mut self,
        path: &Path,
        o: &Config,
        euid: u32,
        copies: &Path,
    ) -> io::Result<Saved> {
        self.save_with(path, o, euid, copies, overwrite)
    }
    /// `save_by`, with `overwrite` doing any in-place write.
    pub(super) fn save_with(
        &mut self,
        path: &Path,
        o: &Config,
        euid: u32,
        copies: &Path,
        overwrite: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
    ) -> io::Result<Saved> {
        if o.view || o.restricted && !self.path.as_os_str().is_empty() && self.path != path {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let bytes = self.encoded(o);
        let new = o.restricted && self.path.as_os_str().is_empty();
        if o.backup && !o.restricted && path.try_exists()? {
            let mut backup = path.as_os_str().to_owned();
            backup.push("~");
            let old = fs::read(path)?;
            let tmp = path.with_file_name(format!(".nano-backup-{}", std::process::id()));
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::File::options()
                .mode(0o600)
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            if let Err(e) = file
                .write_all(&old)
                .and_then(|_| file.set_permissions(fs::metadata(path)?.permissions()))
                .and_then(|_| fs::rename(&tmp, &backup))
            {
                let _ = fs::remove_file(tmp);
                return Err(e);
            }
        }
        use std::os::unix::fs::MetadataExt;
        let existing = path.try_exists()?;
        if new && existing {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let target = if existing {
            fs::canonicalize(path)?
        } else {
            path.to_owned()
        };
        let meta = if existing {
            let meta = fs::metadata(&target)?;
            if !meta.is_file() {
                return Err(io::Error::other("not a regular file"));
            }
            // Replacing a directory entry must still require file write access.
            fs::File::options().write(true).open(&target)?;
            Some(meta)
        } else {
            None
        };
        // A rename would give another account's file to this one, and would
        // split a file with several links, so those files are written in place.
        let rename = meta
            .as_ref()
            .is_none_or(|m| (euid == 0 || m.uid() == euid) && m.nlink() == 1);
        let (file, method) = match rename.then(|| rename_into(&target, &bytes, meta.as_ref())) {
            Some(Ok(Some(file))) => (file, Saved::Replaced),
            Some(Err(e)) => return Err(e),
            None | Some(Ok(None)) => (
                write_in_place(&target, &bytes, copies, overwrite)?,
                Saved::InPlace,
            ),
        };
        self.disk = Some(file.metadata()?);
        self.path = path.to_owned();
        self.saved = Some(self.undo.len());
        Ok(method)
    }
    pub fn replace(&mut self, range: Range<usize>, text: &[u8]) {
        if self.saved.is_some_and(|s| s > self.undo.len()) {
            self.saved = None
        }
        let start = range.start;
        let before = self.data.splice(range, text.iter().copied()).collect();
        self.undo.push(Change {
            start,
            before,
            after: text.to_vec(),
            cursor: self.pos,
        });
        self.redo.clear();
        self.pos = start + text.len();
        self.mark = None;
    }
    pub fn type_byte(&mut self, c: u8, continued: bool) {
        if continued {
            if let Some(last) = self.undo.last_mut() {
                self.data.insert(self.pos, c);
                last.after.push(c);
                self.pos += 1;
                return;
            }
        }
        self.insert(&[c]);
    }
    pub fn insert(&mut self, text: &[u8]) {
        self.replace(self.pos..self.pos, text)
    }
    pub fn undo(&mut self, redo: bool) {
        let (src, dst) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(c) = src.pop() {
            let (old, new) = if redo {
                (&c.before, &c.after)
            } else {
                (&c.after, &c.before)
            };
            self.data
                .splice(c.start..c.start + old.len(), new.iter().copied());
            self.pos = if redo { c.start + new.len() } else { c.cursor };
            self.mark = None;
            dst.push(c)
        }
    }
    pub fn prev(&self) -> usize {
        self.pos
            - self.data[..self.pos]
                .units()
                .next_back()
                .map_or(0, |u| u.width())
    }
    pub fn next(&self) -> usize {
        self.pos
            + self.data[self.pos..]
                .units()
                .next()
                .map_or(0, |u| u.width())
    }
    pub fn start(&self) -> usize {
        self.data[..self.pos]
            .iter()
            .rposition(|&c| c == 10)
            .map_or(0, |i| i + 1)
    }
    pub fn end(&self) -> usize {
        self.data[self.pos..]
            .iter()
            .position(|&c| c == 10)
            .map_or(self.data.len(), |i| i + self.pos)
    }
    pub fn row(&self) -> usize {
        self.data[..self.pos].iter().filter(|&&c| c == 10).count()
    }
    pub fn goto(&mut self, row: usize, col: usize) {
        self.pos = if row == 0 {
            0
        } else {
            self.data
                .iter()
                .enumerate()
                .filter(|(_, c)| **c == 10)
                .nth(row - 1)
                .map_or(self.data.len(), |(i, _)| i + 1)
        };
        self.pos += self.data[self.pos..self.end()]
            .units()
            .take(col)
            .map(|u| u.width())
            .sum::<usize>();
    }
    pub fn justify(&mut self, width: usize) {
        let mut start = self.start();
        let mut end = self.end();
        if self.data[start..end].trim_ascii().is_empty() {
            return;
        }
        while start > 0 {
            let prev = self.data[..start - 1]
                .iter()
                .rposition(|&c| c == 10)
                .map_or(0, |i| i + 1);
            if self.data[prev..start - 1].trim_ascii().is_empty() {
                break;
            }
            start = prev;
        }
        while end < self.data.len() {
            let next = self.data[end + 1..].split(|&c| c == 10).next().unwrap();
            if next.trim_ascii().is_empty() {
                break;
            }
            end += next.len() + 1;
        }
        let paragraph = &self.data[start..end];
        let mut text = paragraph[..paragraph.len() - paragraph.trim_ascii_start().len()].to_vec();
        let mut x = bu_screen::columns(&text);
        for (i, w) in paragraph
            .split(u8::is_ascii_whitespace)
            .filter(|w| !w.is_empty())
            .enumerate()
        {
            let n = bu_screen::columns(w);
            if i > 0 {
                if x + 1 + n > width {
                    text.push(10);
                    x = 0
                } else {
                    text.push(32);
                    x += 1
                }
            }
            text.extend(w);
            x += n;
        }
        if text != paragraph {
            self.replace(start..end, &text)
        }
    }
    pub fn vertical(&mut self, by: isize) {
        let col = self.data[self.start()..self.pos].units().count();
        self.goto(self.row().saturating_add_signed(by), col)
    }
    pub fn search(&mut self, pattern: &[u8], regex: bool, case: bool) -> Option<Range<usize>> {
        self.find_from(pattern, regex, case, self.next(), true)
    }
    pub fn find_from(
        &mut self,
        pattern: &[u8],
        regex: bool,
        case: bool,
        start: usize,
        wrap: bool,
    ) -> Option<Range<usize>> {
        if pattern.is_empty() {
            return None;
        }

        let found = if regex {
            let r = bu_regex::Regex::new_bytes(
                pattern,
                bu_regex::Options {
                    icase: !case,
                    newline: true,
                    ..Default::default()
                },
            )
            .ok()?;
            r.find_at_bytes(&self.data, start).ok()?.or_else(|| {
                if !wrap {
                    None
                } else {
                    r.find_bytes(&self.data).ok().flatten()
                }
            })?
        } else {
            let find = |i: usize| {
                self.data[i..]
                    .windows(pattern.len())
                    .position(|w| {
                        if case {
                            w == pattern
                        } else {
                            w.eq_ignore_ascii_case(pattern)
                        }
                    })
                    .map(|n| i + n)
            };
            let i = find(start).or_else(|| if wrap { find(0) } else { None })?;
            i..i + pattern.len()
        };
        self.pos = found.start;
        Some(found)
    }
}
