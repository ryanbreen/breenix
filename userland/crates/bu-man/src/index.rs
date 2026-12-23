//! The index of a manual hierarchy: `index.db` in its cache directory. The
//! format is this project's own, documented in mandb(8): a header line, one
//! `D` line for each section directory, one `U` line for each file without an
//! entry, and one `E` line for each name, with tabs between fields.
use crate::name;
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

pub const FILE: &str = "index.db";
const HEADER: &str = "wonderland-man-index 1";

/// How a name was found, in the order of preference between two entries for
/// one name and section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A page.
    Page,
    /// A page that only includes, or links to, another.
    Alias,
    /// Another name in a page's NAME section.
    Name,
    /// A formatted page without a source.
    Cat,
    /// Another name in such a page.
    CatName,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Page,
        Self::Alias,
        Self::Name,
        Self::Cat,
        Self::CatName,
    ];
    pub fn letter(self) -> char {
        ['A', 'B', 'C', 'D', 'E'][self as usize]
    }
    /// Whether the entry's name is a file's own.
    pub fn is_file(self) -> bool {
        !matches!(self, Self::Name | Self::CatName)
    }
    pub fn is_cat(self) -> bool {
        matches!(self, Self::Cat | Self::CatName)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// The file name's extension, such as `3pm`.
    pub extension: String,
    /// The section directory's, such as `3`.
    pub section: String,
    pub modified: (i64, u32),
    pub kind: Kind,
    /// For Name and CatName, the file's own name.
    pub pointer: String,
    pub filters: String,
    pub compression: String,
    pub summary: String,
}

/// A section directory and its modification time when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directory {
    pub name: String,
    pub modified: (i64, u32),
}

/// A file in a section directory that gave no entry, and its modification
/// time when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unindexed {
    pub file: String,
    /// The section directory's, as an entry has it.
    pub section: String,
    pub modified: (i64, u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub directories: Vec<Directory>,
    pub unindexed: Vec<Unindexed>,
    pub entries: Vec<Entry>,
}

fn escape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for c in field.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            _ => match name::byte(c) {
                Some(byte) => out += &format!("\\x{byte:02x}"),
                None => out.push(c),
            },
        }
    }
    out
}

fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('x') => {
                    let digits: String = chars.by_ref().take(2).collect();
                    let byte = u8::from_str_radix(&digits, 16).unwrap_or(b'?');
                    name::stand_in(byte)
                }
                Some(other) => other,
                None => '\\',
            },
            _ => c,
        });
    }
    out
}

fn parse(text: &str) -> Option<Index> {
    let mut lines = text.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let mut index = Index::default();
    for line in lines {
        let fields: Vec<String> = line.split('\t').map(unescape).collect();
        let time = |i: usize| Some((fields[i].parse().ok()?, fields[i + 1].parse().ok()?));
        match (fields[0].as_str(), fields.len()) {
            ("D", 4) => index.directories.push(Directory {
                name: fields[1].clone(),
                modified: time(2)?,
            }),
            ("U", 5) => index.unindexed.push(Unindexed {
                file: fields[1].clone(),
                section: fields[2].clone(),
                modified: time(3)?,
            }),
            ("E", 11) => index.entries.push(Entry {
                name: fields[1].clone(),
                extension: fields[2].clone(),
                section: fields[3].clone(),
                modified: time(4)?,
                kind: *Kind::ALL
                    .iter()
                    .find(|k| fields[6].chars().eq([k.letter()]))?,
                pointer: fields[7].clone(),
                filters: fields[8].clone(),
                compression: fields[9].clone(),
                summary: fields[10].clone(),
            }),
            _ => return None,
        }
    }
    Some(index)
}

/// Sort names without case first, so that a name's entries stay together.
pub fn order(a: &Entry, b: &Entry) -> Ordering {
    let key = |e: &Entry| e.name.to_lowercase();
    key(a)
        .cmp(&key(b))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.extension.cmp(&b.extension))
        .then_with(|| a.kind.cmp(&b.kind))
}

impl Index {
    /// Read an index. A file in another format is invalid data.
    pub fn read(path: &Path) -> io::Result<Self> {
        String::from_utf8(fs::read(path)?)
            .ok()
            .and_then(|text| parse(&text))
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    /// Replace the index in one step, so that a reader sees the old or the
    /// new one whole.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut text = format!("{HEADER}\n");
        for d in &self.directories {
            text += &format!(
                "D\t{}\t{}\t{}\n",
                escape(&d.name),
                d.modified.0,
                d.modified.1
            );
        }
        for u in &self.unindexed {
            text += &format!(
                "U\t{}\t{}\t{}\t{}\n",
                escape(&u.file),
                escape(&u.section),
                u.modified.0,
                u.modified.1
            );
        }
        for e in &self.entries {
            let fields = [
                "E",
                &escape(&e.name),
                &escape(&e.extension),
                &escape(&e.section),
                &e.modified.0.to_string(),
                &e.modified.1.to_string(),
                &e.kind.letter().to_string(),
                &escape(&e.pointer),
                &escape(&e.filters),
                &escape(&e.compression),
                &escape(&e.summary),
            ];
            text += &fields.join("\t");
            text.push('\n');
        }
        let temporary = path.with_file_name(format!("{FILE}.{}", std::process::id()));
        // A crashed run may have left a file under this process's number.
        let _ = fs::remove_file(&temporary);
        let result = File::create_new(&temporary)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .and_then(|()| fs::rename(&temporary, path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}
