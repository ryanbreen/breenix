//! The Trash, in the layout of the freedesktop.org Trash specification: a `files` folder
//! holding the items and an `info` folder holding, for each, a `NAME.trashinfo` file with the
//! item's original path and the time it was trashed. Keeping that layout lets other tools
//! that follow the specification see the same Trash.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trash {
    pub files: PathBuf,
    pub info: PathBuf,
}

impl Trash {
    /// The home Trash: `$XDG_DATA_HOME/Trash`, or `~/.local/share/Trash`.
    pub fn for_home(home: &Path, data_home: Option<&Path>) -> Self {
        let base = match data_home {
            Some(d) if d.is_absolute() => d.join("Trash"),
            _ => home.join(".local/share/Trash"),
        };
        Self { files: base.join("files"), info: base.join("info") }
    }

    /// Make the Trash's folders, readable by their owner alone.
    pub fn ensure(&self) -> io::Result<()> {
        let mut b = fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(&self.files)?;
        b.create(&self.info)
    }

    /// Whether `path` is an item in the Trash (or inside one).
    pub fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.files) && path != self.files
    }

    /// Whether dragged items may land in `folder`: anywhere outside the Trash, or the Trash
    /// itself (which trashes them), but not inside a trashed item, since an item put there
    /// keeps its own record at the top and would go back inside that item's folder.
    pub fn takes_drops(&self, folder: &Path) -> bool {
        !self.holds(folder)
    }

    /// Whether the Trash has no items.
    pub fn is_empty(&self) -> bool {
        fs::read_dir(&self.files).map_or(true, |mut d| d.next().is_none())
    }

    /// The record of `item` (a path in `files`).
    pub fn info_for(&self, item: &Path) -> PathBuf {
        let mut name = item.file_name().unwrap_or_default().to_os_string();
        name.push(".trashinfo");
        self.info.join(name)
    }

    /// Claim a name in the Trash for `original`, trashed at `now` (local seconds): writes its
    /// record first, so a crash between the two steps leaves a record without an item rather
    /// than an item no one can put back. Returns where the item goes and its record.
    pub fn reserve(&self, original: &Path, now_local: i64) -> io::Result<(PathBuf, PathBuf)> {
        self.ensure()?;
        let name = original.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name"))?;
        for n in 1u32.. {
            let candidate = if n == 1 { name.to_os_string() } else { numbered(name, n) };
            let item = self.files.join(&candidate);
            if item.symlink_metadata().is_ok() {
                continue;
            }
            let info = self.info_for(&item);
            let mut file = match fs::OpenOptions::new().write(true).create_new(true).open(&info) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let record = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", encode(original.as_os_str().as_bytes()), date(now_local));
            if let Err(e) = file.write_all(record.as_bytes()) {
                let _ = fs::remove_file(&info);
                return Err(e);
            }
            return Ok((item, info));
        }
        unreachable!()
    }

    /// Whether `path` is one of the Trash's items itself, not something inside one: only those
    /// have records, so only those can be put back.
    pub fn is_item(&self, path: &Path) -> bool {
        path.parent() == Some(self.files.as_path()) && path.file_name().is_some()
    }

    /// Where `item` came from, from its record. An entry inside a trashed folder has no record
    /// of its own (a record with its name belongs to another item), so it is refused.
    pub fn original(&self, item: &Path) -> io::Result<PathBuf> {
        if !self.is_item(item) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "only items at the top of the Trash can be put back"));
        }
        let text = fs::read(self.info_for(item))?;
        text.split(|&b| b == b'\n')
            .find_map(|line| line.strip_prefix(b"Path="))
            .map(|p| PathBuf::from(OsStr::from_bytes(&decode(p))))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the Trash has no record of where it came from"))
    }
}

/// `name 2`, `name 3`, ... keeping a file's extension after the number.
fn numbered(name: &OsStr, n: u32) -> std::ffi::OsString {
    let bytes = name.as_bytes();
    let (stem, ext) = split_ext(bytes);
    let mut out = stem.to_vec();
    out.extend_from_slice(format!(" {n}").as_bytes());
    out.extend_from_slice(ext);
    OsStr::from_bytes(&out).to_os_string()
}

/// A name's stem and its extension with the dot (an empty extension for a name without a
/// dot; a leading dot belongs to the stem).
pub fn split_ext(name: &[u8]) -> (&[u8], &[u8]) {
    match name.iter().rposition(|&b| b == b'.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, &[]),
    }
}

/// Percent-encode a path as the specification's `Path` key holds it: bytes outside the URI
/// unreserved set and `/` become `%XX`.
pub fn encode(path: &[u8]) -> String {
    let mut out = String::new();
    for &b in path {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode(text: &[u8]) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%' && i + 2 < text.len() {
            if let (Some(h), Some(l)) = (hex(text[i + 1]), hex(text[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(text[i]);
        i += 1;
    }
    out
}

/// Local seconds as `YYYY-MM-DDThh:mm:ss`.
pub fn date(local: i64) -> String {
    let (days, secs) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// The Gregorian date `days` after 1970-01-01.
pub fn civil(days: i64) -> (i64, u32, u32) {
    // Count in 400-year eras from 0000-03-01, so leap days fall at the end of each year.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}
