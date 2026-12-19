//! The file and the edits that are not saved yet. Only the edits and one
//! aligned piece of the file are in memory.
use std::{
    collections::BTreeMap,
    fs::{File, Metadata},
    io::{self, Seek, SeekFrom},
    os::unix::fs::{FileExt, FileTypeExt},
};

/// Reads start and end at multiples of this, as raw devices require.
const PIECE: usize = 64 * 1024;
/// A search looks at this many positions before it can be interrupted.
pub(super) const STEP: usize = 1024 * 1024;

pub(super) struct Editor {
    file: File,
    regular: bool,
    /// The length of the file, or the largest offset for a device that does
    /// not report a size.
    saved: u64,
    len: u64,
    /// New bytes by position. Positions past the saved length have one each.
    changes: BTreeMap<u64, u8>,
    /// Bytes of the file, where they start, and how many were wanted.
    piece: Vec<u8>,
    start: u64,
    wanted: usize,
    pub(super) pos: u64,
    pub(super) low: bool,
    pub(super) ascii: bool,
}
pub(super) struct Search {
    needle: Vec<u8>,
    reverse: bool,
    at: u64,
}
pub(super) enum Progress {
    Found,
    Missing,
    Unfinished,
}
fn device(meta: &Metadata) -> bool {
    meta.file_type().is_block_device() || meta.file_type().is_char_device()
}
impl Editor {
    /// Check that the first bytes can be read too.
    pub(super) fn new(mut file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        let regular = meta.is_file();
        let saved = if regular {
            meta.len()
        } else if device(&meta) {
            match file.seek(SeekFrom::End(0)) {
                Ok(0) | Err(_) => i64::MAX as u64,
                Ok(n) => n,
            }
        } else {
            return Err(io::Error::other("expected a regular file or a device"));
        };
        let mut editor = Self {
            file,
            regular,
            saved,
            len: saved,
            changes: BTreeMap::new(),
            piece: Vec::new(),
            start: 0,
            wanted: 0,
            pos: 0,
            low: false,
            ascii: false,
        };
        editor.bytes(0, 1)?;
        Ok(editor)
    }
    /// The length, unless this is a device that does not report a size.
    pub(super) fn size(&self) -> Option<u64> {
        (self.len != i64::MAX as u64).then_some(self.len)
    }
    pub(super) fn modified(&self) -> bool {
        !self.changes.is_empty()
    }
    pub(super) fn changed(&self, at: u64) -> bool {
        self.changes.contains_key(&at)
    }
    pub(super) fn seek(&mut self, n: u64) {
        self.pos = n.min(self.len);
        self.low = false
    }
    /// The saved bytes of a range, which must be in the file.
    fn original(&mut self, at: u64, count: usize) -> io::Result<&[u8]> {
        let held = at
            .checked_sub(self.start)
            .is_some_and(|skip| skip + count as u64 <= self.wanted as u64);
        if !held {
            let skip = (at % PIECE as u64) as usize;
            let wanted = (skip + count).next_multiple_of(PIECE);
            let start = at - skip as u64;
            let mut piece = vec![0; wanted];
            let mut filled = 0;
            while filled < wanted {
                let room = &mut piece[filled..];
                match self.file.read_at(room, start + filled as u64) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                    // Show what precedes an unreadable part.
                    Err(_) if filled >= skip + count => break,
                    Err(e) => return Err(e),
                }
            }
            piece.truncate(filled);
            if filled < skip + count {
                if self.regular {
                    return Err(io::Error::other("file length changed"));
                }
                self.saved = self.saved.min(start + filled as u64);
                self.len = self.saved;
                self.pos = self.pos.min(self.len);
            }
            (self.piece, self.start, self.wanted) = (piece, start, wanted);
        }
        let from = ((at - self.start) as usize).min(self.piece.len());
        let to = (from + count).min(self.piece.len());
        Ok(&self.piece[from..to])
    }
    /// The bytes of a range as edited, up to the end.
    pub(super) fn bytes(&mut self, at: u64, count: usize) -> io::Result<Vec<u8>> {
        let within = |len: u64| len.saturating_sub(at).min(count as u64) as usize;
        let mut bytes = match within(self.saved) {
            0 => Vec::new(),
            n => self.original(at, n)?.to_vec(),
        };
        let end = at + within(self.len) as u64;
        for (&i, &b) in self.changes.range(at..end.max(at)) {
            match bytes.get_mut((i - at) as usize) {
                Some(byte) => *byte = b,
                None => bytes.push(b),
            }
        }
        Ok(bytes)
    }
    /// Return false at the end of a device, which cannot grow.
    pub(super) fn put(&mut self, b: u8) -> io::Result<bool> {
        if self.pos >= self.saved {
            if !self.regular {
                return Ok(false);
            }
            self.len = self.len.max(self.pos + 1);
        } else if self.original(self.pos, 1)?.first() == Some(&b) {
            self.changes.remove(&self.pos);
            return Ok(true);
        }
        self.changes.insert(self.pos, b);
        Ok(true)
    }
    /// Move back, and take back the change there.
    pub(super) fn undo(&mut self) {
        self.seek(self.pos.saturating_sub(u64::from(!self.low)));
        if self.pos >= self.saved {
            self.len = self.pos;
            self.changes.split_off(&self.pos);
        } else {
            self.changes.remove(&self.pos);
        }
    }
    pub(super) fn undo_all(&mut self) {
        self.changes.clear();
        self.len = self.saved;
        self.seek(self.pos);
    }
    /// Keep the original inode, and write only the edited ranges.
    pub(super) fn save(&mut self) -> io::Result<()> {
        if self.changes.is_empty() {
            return Ok(());
        }
        if self.regular {
            let len = self.file.metadata()?.len();
            if len < self.saved || (len > self.saved && self.len > self.saved) {
                return Err(io::Error::other("file length changed"));
            }
        }
        let mut run = Vec::new();
        let mut next = 0;
        for (&i, &b) in &self.changes {
            if i != next || run.len() == PIECE {
                self.file.write_all_at(&run, next - run.len() as u64)?;
                run.clear();
            }
            run.push(b);
            next = i + 1;
        }
        self.file.write_all_at(&run, next - run.len() as u64)?;
        self.saved = self.len;
        self.changes.clear();
        self.wanted = 0;
        Ok(())
    }
    pub(super) fn search(&self, needle: Vec<u8>, reverse: bool) -> Search {
        Search {
            needle,
            reverse,
            at: if reverse { self.pos } else { self.pos + 1 },
        }
    }
    /// Look at the next positions, and move to a match.
    pub(super) fn find(&mut self, search: &mut Search) -> io::Result<Progress> {
        let Some(overlap) = search.needle.len().checked_sub(1) else {
            return Ok(Progress::Missing);
        };
        let (from, count) = if search.reverse {
            let from = search.at.saturating_sub(STEP as u64);
            (from, (search.at - from) as usize)
        } else {
            (search.at, STEP)
        };
        // Keep the piece on the screen, in case this one cannot be read.
        let shown = (std::mem::take(&mut self.piece), self.start, self.wanted);
        self.wanted = 0;
        let bytes = self.bytes(from, count + overlap);
        (self.piece, self.start, self.wanted) = shown;
        let bytes = bytes?;
        let mut windows = bytes.windows(search.needle.len());
        let found = if search.reverse {
            windows.rposition(|s| s == search.needle)
        } else {
            windows.position(|s| s == search.needle)
        };
        if let Some(n) = found {
            self.seek(from + n as u64);
            return Ok(Progress::Found);
        }
        let last = if search.reverse {
            from == 0
        } else {
            bytes.len() < count + overlap
        };
        search.at = if search.reverse {
            from
        } else {
            from + count as u64
        };
        Ok(if last {
            Progress::Missing
        } else {
            Progress::Unfinished
        })
    }
}
