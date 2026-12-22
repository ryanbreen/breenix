//! The folders a browser has read and the rows its tree shows: each folder's entries, folders
//! first and then by the sort column, with the expanded folders' entries below them. The
//! model reads no disk itself; a folder source reads off the drawing thread and delivers.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::cmp::Ordering;

use super::path;

/// One file or folder as a folder source reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    pub is_dir: bool,
    /// Bytes; ignored for folders.
    pub size: u64,
    /// Seconds after the epoch, when known.
    pub modified: Option<i64>,
    /// Any execute permission bit is set (a program, for a file).
    pub executable: bool,
}

impl Entry {
    pub fn file(name: &[u8], size: u64) -> Self {
        Self { name: name.to_vec(), is_dir: false, size, modified: None, executable: false }
    }
    pub fn folder(name: &[u8]) -> Self {
        Self { name: name.to_vec(), is_dir: true, size: 0, modified: None, executable: false }
    }
    pub fn modified(mut self, secs: i64) -> Self {
        self.modified = Some(secs);
        self
    }
    /// What the entry's icon shows.
    pub fn kind(&self) -> Kind {
        if self.is_dir {
            return Kind::Folder;
        }
        let ext = match self.name.iter().rposition(|&b| b == b'.') {
            Some(i) if i > 0 => &self.name[i + 1..],
            _ => &b""[..],
        };
        let is = |list: &[&[u8]]| list.iter().any(|e| ext.eq_ignore_ascii_case(e));
        if is(&[b"png", b"jpg", b"jpeg", b"gif", b"bmp", b"ppm", b"pgm", b"qoi", b"webp", b"tga", b"ico", b"svg"]) {
            Kind::Image
        } else if is(&[
            b"txt", b"md", b"rs", b"c", b"h", b"cc", b"cpp", b"hpp", b"py", b"sh", b"json", b"toml",
            b"yaml", b"yml", b"conf", b"cfg", b"ini", b"log", b"csv", b"html", b"css", b"js", b"xml",
            b"s", b"asm", b"ld", b"mk", b"tsv", b"rc",
        ]) {
            Kind::Text
        } else if self.executable {
            Kind::Program
        } else {
            Kind::Other
        }
    }
}

/// The icon an entry gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Image,
    Text,
    Program,
    Other,
}

/// What the browser knows of one folder.
pub enum Listing {
    /// Asked for; not delivered yet.
    Loading,
    /// Sorted by the current column; hidden entries included.
    Loaded(Vec<Entry>),
    /// The source's message for a folder that could not be read.
    Failed(Vec<u8>),
}

/// The columns a tree can sort by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Size,
    Modified,
}

/// The sort: a column and its direction. Folders come first whatever the direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: Column,
    pub ascending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self { column: Column::Name, ascending: true }
    }
}

/// One line of the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Entry `i` of the folder's listing.
    Entry(usize),
    /// The folder is being read.
    Loading,
    /// The folder could not be read.
    Failed,
    /// The folder holds no entry to show.
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// An index into the model's folders: the folder this row lists or reports on.
    pub folder: usize,
    pub depth: usize,
    pub kind: RowKind,
}

#[derive(Default)]
pub struct Model {
    folders: Vec<(Vec<u8>, Listing)>,
    index: BTreeMap<Vec<u8>, usize>,
    expanded: BTreeSet<Vec<u8>>,
    /// Folders asked for and not yet handed to a source.
    requests: Vec<Vec<u8>>,
    /// Folders asked for again whose new listing has not arrived; they keep showing the old.
    refreshing: BTreeSet<Vec<u8>>,
    pub rows: Vec<Row>,
    pub show_hidden: bool,
    pub sort: Sort,
}

/// Names starting with a dot are hidden.
pub fn hidden(name: &[u8]) -> bool {
    name.first() == Some(&b'.')
}

fn by_name(a: &Entry, b: &Entry) -> Ordering {
    a.name
        .iter()
        .map(u8::to_ascii_lowercase)
        .cmp(b.name.iter().map(u8::to_ascii_lowercase))
        .then_with(|| a.name.cmp(&b.name))
}

/// Folders first, then by `sort` (names without regard to ASCII case), then by name.
pub fn sort(entries: &mut [Entry], sort: Sort) {
    entries.sort_by(|a, b| {
        let key = match sort.column {
            Column::Name => by_name(a, b),
            Column::Size if a.is_dir || b.is_dir => Ordering::Equal,
            Column::Size => a.size.cmp(&b.size),
            Column::Modified => a.modified.cmp(&b.modified),
        };
        let key = if sort.ascending { key } else { key.reverse() };
        b.is_dir.cmp(&a.is_dir).then(key).then_with(|| by_name(a, b))
    });
}

impl Model {
    /// The folder at `path`, made known (and asked for) if it was not.
    fn slot(&mut self, path: &[u8]) -> usize {
        if let Some(&i) = self.index.get(path) {
            return i;
        }
        self.folders.push((path.to_vec(), Listing::Loading));
        self.index.insert(path.to_vec(), self.folders.len() - 1);
        self.requests.push(path.to_vec());
        self.folders.len() - 1
    }

    pub fn listing(&self, path: &[u8]) -> Option<&Listing> {
        self.index.get(path).map(|&i| &self.folders[i].1)
    }

    pub fn folder_path(&self, folder: usize) -> &[u8] {
        &self.folders[folder].0
    }

    pub fn folder_listing(&self, folder: usize) -> &Listing {
        &self.folders[folder].1
    }

    /// Make `path` known; it is asked for the first time only.
    pub fn want(&mut self, path: &[u8]) {
        self.slot(path);
    }

    /// Ask for `path` again, keeping what was read until the new listing arrives.
    pub fn refresh(&mut self, path: &[u8]) {
        let i = self.slot(path);
        if !matches!(self.folders[i].1, Listing::Loading) && !self.requests.iter().any(|r| r == path) {
            self.requests.push(path.to_vec());
            self.refreshing.insert(path.to_vec());
        }
    }

    /// Whether a folder asked for again has not been answered yet.
    pub fn refreshing(&self) -> bool {
        !self.refreshing.is_empty()
    }

    /// Ask again for the folders read so far.
    pub fn refresh_all(&mut self) {
        let paths: Vec<Vec<u8>> = self.folders.iter().map(|(p, _)| p.clone()).collect();
        for p in paths {
            self.refresh(&p);
        }
    }

    /// The folders to read, oldest first; each is handed out once per ask.
    pub fn take_requests(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.requests)
    }

    pub fn deliver(&mut self, path: &[u8], listing: Result<Vec<Entry>, Vec<u8>>) {
        let i = self.slot(path);
        // A delivery answers the request `slot` may just have queued.
        self.requests.retain(|r| r != path);
        self.refreshing.remove(path);
        self.folders[i].1 = match listing {
            Ok(mut entries) => {
                sort(&mut entries, self.sort);
                Listing::Loaded(entries)
            }
            Err(message) => Listing::Failed(message),
        };
    }

    pub fn set_sort(&mut self, order: Sort) {
        self.sort = order;
        for (_, listing) in &mut self.folders {
            if let Listing::Loaded(entries) = listing {
                sort(entries, order);
            }
        }
    }

    pub fn is_expanded(&self, path: &[u8]) -> bool {
        self.expanded.contains(path)
    }

    /// Open or close a folder's rows; opening one not read yet asks for it.
    pub fn set_expanded(&mut self, path: &[u8], on: bool) {
        if on {
            self.slot(path);
            self.expanded.insert(path.to_vec());
        } else {
            self.expanded.remove(path);
        }
    }

    /// The entry a row shows.
    pub fn entry(&self, row: &Row) -> Option<&Entry> {
        match (row.kind, &self.folders[row.folder].1) {
            (RowKind::Entry(i), Listing::Loaded(entries)) => entries.get(i),
            _ => None,
        }
    }

    /// The full path of an entry row.
    pub fn row_path(&self, row: &Row) -> Option<Vec<u8>> {
        self.entry(row).map(|e| path::join(self.folder_path(row.folder), &e.name))
    }

    /// Rebuild the rows for the tree rooted at `root`.
    pub fn flatten(&mut self, root: &[u8]) {
        let mut rows = core::mem::take(&mut self.rows);
        rows.clear();
        let root = self.slot(root);
        self.visit(root, 0, &mut rows);
        self.rows = rows;
    }

    fn visit(&self, folder: usize, depth: usize, rows: &mut Vec<Row>) {
        let entries = match &self.folders[folder].1 {
            Listing::Loading => return rows.push(Row { folder, depth, kind: RowKind::Loading }),
            Listing::Failed(_) => return rows.push(Row { folder, depth, kind: RowKind::Failed }),
            Listing::Loaded(entries) => entries,
        };
        let before = rows.len();
        let base = &self.folders[folder].0;
        for (i, entry) in entries.iter().enumerate() {
            if !self.show_hidden && hidden(&entry.name) {
                continue;
            }
            rows.push(Row { folder, depth, kind: RowKind::Entry(i) });
            if entry.is_dir && !self.expanded.is_empty() {
                let child = path::join(base, &entry.name);
                if self.expanded.contains(&child) {
                    if let Some(&c) = self.index.get(&child) {
                        self.visit(c, depth + 1, rows);
                    }
                }
            }
        }
        // An open folder without entries says so; the top level's emptiness is the
        // browser's to draw.
        if rows.len() == before && depth > 0 {
            rows.push(Row { folder, depth, kind: RowKind::Empty });
        }
    }

    /// The row showing `path`, if the tree shows it.
    pub fn find(&self, path: &[u8]) -> Option<usize> {
        let (parent, name) = path::split(path);
        let folder = *self.index.get(parent)?;
        self.rows.iter().position(|row| row.folder == folder && self.entry(row).is_some_and(|e| e.name == name))
    }

    /// The row of the folder that lists `row`, if the tree shows it.
    pub fn parent_row(&self, row: usize) -> Option<usize> {
        let depth = self.rows[row].depth;
        if depth == 0 {
            return None;
        }
        (0..row).rev().find(|&i| self.rows[i].depth == depth - 1 && matches!(self.rows[i].kind, RowKind::Entry(_)))
    }

    /// The first row after `from` (wrapping, `from` itself last) for which `ok` holds whose
    /// name starts with `prefix`, ignoring ASCII case. Starting after `from` lets one letter
    /// typed again step through the names that start with it.
    pub fn jump(&self, from: usize, prefix: &[u8], ok: impl Fn(usize) -> bool) -> Option<usize> {
        let n = self.rows.len();
        (1..=n).map(|k| (from + k) % n).find(|&i| {
            ok(i) && self.entry(&self.rows[i])
                .is_some_and(|e| e.name.len() >= prefix.len() && e.name[..prefix.len()].eq_ignore_ascii_case(prefix))
        })
    }
}
