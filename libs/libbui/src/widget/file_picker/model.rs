//! The folders a picker has read, and the rows its tree shows: each folder's entries, folders
//! first and then by name without regard to case, with the expanded folders' entries below
//! them. Nothing here reads the disk; the app reads a folder off the drawing thread and
//! delivers it (`FilePicker::deliver`).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use super::path;
use super::FileEntry;

/// What the picker knows of one folder.
pub enum Listing {
    /// Asked for; the app has not delivered it.
    Loading,
    /// Sorted, hidden entries included.
    Loaded(Vec<FileEntry>),
    /// The app's message for a folder that could not be read.
    Failed(Vec<u8>),
}

/// One line of the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// `entry` of `folder`'s listing.
    Entry(usize),
    /// `folder` is being read.
    Loading,
    /// `folder` could not be read.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// An index into the model's folders: the folder this row lists, or is loading.
    pub folder: usize,
    pub depth: usize,
    pub kind: RowKind,
}

#[derive(Default)]
pub struct Model {
    folders: Vec<(Vec<u8>, Listing)>,
    index: BTreeMap<Vec<u8>, usize>,
    expanded: BTreeSet<Vec<u8>>,
    pub rows: Vec<Row>,
    pub show_hidden: bool,
}

/// Folders first, then by name without regard to ASCII case, then byte order.
pub fn sort(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name.iter().map(u8::to_ascii_lowercase).cmp(b.name.iter().map(u8::to_ascii_lowercase))
                .then_with(|| a.name.cmp(&b.name))
        })
    });
}

pub fn hidden(name: &[u8]) -> bool {
    name.first() == Some(&b'.')
}

impl Model {
    /// The folder at `path`, made known if it was not.
    fn slot(&mut self, path: &[u8]) -> usize {
        if let Some(&i) = self.index.get(path) {
            return i;
        }
        self.folders.push((path.to_vec(), Listing::Loading));
        self.index.insert(path.to_vec(), self.folders.len() - 1);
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

    /// Mark `path` as being read unless it is already known. Returns true when it was not.
    pub fn want(&mut self, path: &[u8]) -> bool {
        let known = self.index.contains_key(path);
        self.slot(path);
        !known
    }

    /// Mark `path` as being read again, keeping what was read before until the new listing
    /// arrives.
    pub fn refresh(&mut self, path: &[u8]) {
        self.slot(path);
    }

    pub fn deliver(&mut self, path: &[u8], listing: Result<Vec<FileEntry>, Vec<u8>>) {
        let i = self.slot(path);
        self.folders[i].1 = match listing {
            Ok(mut entries) => {
                sort(&mut entries);
                Listing::Loaded(entries)
            }
            Err(message) => Listing::Failed(message),
        };
    }

    pub fn is_expanded(&self, path: &[u8]) -> bool {
        self.expanded.contains(path)
    }

    pub fn set_expanded(&mut self, path: &[u8], on: bool) {
        if on {
            self.expanded.insert(path.to_vec());
        } else {
            self.expanded.remove(path);
        }
    }

    /// The entry a row shows.
    pub fn entry(&self, row: &Row) -> Option<&FileEntry> {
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
        match &self.folders[folder].1 {
            Listing::Loading => rows.push(Row { folder, depth, kind: RowKind::Loading }),
            Listing::Failed(_) => rows.push(Row { folder, depth, kind: RowKind::Failed }),
            Listing::Loaded(entries) => {
                let base = &self.folders[folder].0;
                for (i, entry) in entries.iter().enumerate() {
                    if !self.show_hidden && hidden(&entry.name) {
                        continue;
                    }
                    rows.push(Row { folder, depth, kind: RowKind::Entry(i) });
                    if entry.is_dir && !self.expanded.is_empty() {
                        let child = path::join(base, &entry.name);
                        if self.expanded.contains(&child) {
                            let index = self.index.get(&child).copied();
                            match index {
                                Some(c) => self.visit(c, depth + 1, rows),
                                None => rows.push(Row { folder, depth: depth + 1, kind: RowKind::Loading }),
                            }
                        }
                    }
                }
            }
        }
    }

    /// The row showing `path`, if the tree shows it.
    pub fn find(&self, path: &[u8]) -> Option<usize> {
        let (parent, name) = path::split(path);
        let folder = *self.index.get(parent)?;
        self.rows.iter().position(|row| {
            row.folder == folder && self.entry(row).is_some_and(|e| e.name == name)
        })
    }

    /// The row of the folder that lists `row`, if the tree shows it.
    pub fn parent_row(&self, row: usize) -> Option<usize> {
        let depth = self.rows[row].depth;
        if depth == 0 {
            return None;
        }
        (0..row).rev().find(|&i| self.rows[i].depth == depth - 1 && matches!(self.rows[i].kind, RowKind::Entry(_)))
    }

    /// The next row at or after `from` (wrapping) whose name starts with `prefix`, ignoring
    /// ASCII case.
    pub fn jump(&self, from: usize, prefix: &[u8]) -> Option<usize> {
        let n = self.rows.len();
        (0..n).map(|k| (from + k) % n.max(1)).find(|&i| {
            self.entry(&self.rows[i]).is_some_and(|e| {
                e.name.len() >= prefix.len() && e.name[..prefix.len()].eq_ignore_ascii_case(prefix)
            })
        })
    }
}
