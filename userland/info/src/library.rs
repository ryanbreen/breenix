//! Finding manuals: INFOPATH, the names a manual's file can have, the "dir"
//! menus, and the way from a menu entry or a reference to a node.
use crate::manual::{parts, Manual, Page, Reference};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

const DEFAULT: [&str; 3] = ["/usr/local/share/info", "/usr/share/info", "."];
const SUFFIXES: [&str; 4] = ["", ".info", "-info", ".inf"];
const COMPRESSED: [&str; 6] = ["", ".gz", ".xz", ".bz2", ".zst", ".lzma"];

pub struct Library {
    path: Vec<PathBuf>,
    open: RefCell<HashMap<PathBuf, Rc<Manual>>>,
}

/// A node on view, and the byte of its page to go to.
#[derive(Clone)]
pub struct Place {
    pub source: Source,
    pub point: usize,
}

#[derive(Clone)]
pub enum Source {
    /// The menu of every manual.
    Directory,
    Node(Rc<Manual>, usize),
}

impl Place {
    pub fn node(manual: &Rc<Manual>, node: usize) -> Self {
        Self {
            source: Source::Node(manual.clone(), node),
            point: 0,
        }
    }

    pub fn page(&self, library: &Library) -> Page {
        match &self.source {
            Source::Directory => library.directory(),
            Source::Node(manual, node) => manual.page(*node),
        }
    }

    /// The node in the form of the reference's messages.
    pub fn name(&self) -> String {
        match &self.source {
            Source::Directory => "(dir)Top".into(),
            Source::Node(manual, node) => {
                format!("({}){}", manual.file, manual.nodes[*node].name)
            }
        }
    }

    pub fn same_node(&self, other: &Self) -> bool {
        match (&self.source, &other.source) {
            (Source::Directory, Source::Directory) => true,
            (Source::Node(a, i), Source::Node(b, j)) => i == j && a.path == b.path,
            _ => false,
        }
    }

    pub fn manual(&self) -> Option<&Rc<Manual>> {
        match &self.source {
            Source::Directory => None,
            Source::Node(manual, _) => Some(manual),
        }
    }
}

/// The text of a manual's file, whatever compressed it.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?.read_to_end(&mut data)?;
    let mut text = Vec::new();
    match data.as_slice() {
        [0x1f, 0x8b, ..] => {
            let mut work = bu_flate::Work::default();
            bu_flate::decode(&mut &data[..], &mut text, bu_flate::Format::Gzip, &mut work)?;
        }
        [b'B', b'Z', b'h', ..] => {
            bu_bzip2::decode(&data[..], &mut text, &mut bu_bzip2::Meter::default()).map_err(
                |e| match e {
                    bu_bzip2::DecodeError::Io(e) => e,
                    _ => io::Error::new(io::ErrorKind::InvalidData, "Damaged bzip2 data"),
                },
            )?;
        }
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] | [0x5d, 0, 0, ..] => {
            let options = bu_xz::Options::default();
            bu_xz::decode(&data[..], &mut text, options, &mut bu_xz::Meter::default())?;
        }
        [0x28, 0xb5, 0x2f, 0xfd, ..] => bu_zstd::cat(&data[..], &mut text)?,
        _ => return Ok(data),
    }
    Ok(text)
}

/// "(file)node" in its two parts. Without a file, all of it is the node.
pub fn split(target: &str) -> (Option<&str>, &str) {
    target
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(')'))
        .map_or((None, target), |(file, node)| (Some(file), node.trim()))
}

/// Find a menu entry by its label, or by the start of one, in any case.
pub fn entry<'a>(
    entries: impl Iterator<Item = &'a Reference> + Clone,
    word: &str,
) -> Option<&'a Reference> {
    let word = word.to_lowercase();
    let mut labels = entries.clone();
    labels.find(|r| r.label.to_lowercase() == word).or_else(|| {
        entries
            .clone()
            .find(|r| r.label.to_lowercase().starts_with(&word))
    })
}

impl Library {
    /// `first` comes before INFOPATH. An empty name in INFOPATH stands for the
    /// default directories, and so does an INFOPATH that is unset.
    pub fn new(first: &[&OsStr], variable: Option<&OsStr>) -> Self {
        let mut path: Vec<PathBuf> = first.iter().map(PathBuf::from).collect();
        let list = variable.map_or(&b""[..], OsStr::as_bytes);
        for name in list.split(|&b| b == b':') {
            if name.is_empty() {
                path.extend(DEFAULT.map(PathBuf::from));
            } else {
                path.push(OsStr::from_bytes(name).into());
            }
        }
        let mut seen = Vec::new();
        path.retain(|p| {
            !seen.contains(p) && {
                seen.push(p.clone());
                true
            }
        });
        Self {
            path,
            open: RefCell::default(),
        }
    }

    /// The file for a name in a directory.
    fn file(directory: &Path, name: &str) -> Option<PathBuf> {
        let names = SUFFIXES.iter().flat_map(|suffix| {
            COMPRESSED
                .iter()
                .map(move |compressed| format!("{name}{suffix}{compressed}"))
        });
        names.map(|name| directory.join(name)).find(|p| p.is_file())
    }

    /// The files for a manual's name along the path, one for each directory. A
    /// name with a slash is a path itself.
    pub fn find(&self, name: &str) -> Vec<PathBuf> {
        if name.is_empty() {
            return Vec::new();
        }
        if name.contains('/') {
            return Self::file(Path::new(""), name).into_iter().collect();
        }
        self.path
            .iter()
            .filter_map(|directory| Self::file(directory, name))
            .map(|path| match path.as_os_str().as_bytes()[0] {
                b'/' | b'.' => path,
                _ => Path::new(".").join(path),
            })
            .collect()
    }

    pub fn load(&self, path: &Path) -> io::Result<Rc<Manual>> {
        if let Some(manual) = self.open.borrow().get(path) {
            return Ok(manual.clone());
        }
        let text = read(path)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = COMPRESSED[1..]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .unwrap_or(&name)
            .to_string();
        let split = parts(&text);
        let mut manual = Manual::new(path.to_path_buf(), name, text);
        for part in split {
            // The parts are beside the first file, compressed as it is.
            let directory = path.parent().unwrap_or(Path::new(""));
            let part = COMPRESSED
                .iter()
                .map(|suffix| directory.join(format!("{part}{suffix}")))
                .find(|path| path.is_file());
            if let Some(part) = part {
                manual.append(&read(&part)?);
            }
        }
        if manual.nodes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Not an Info file",
            ));
        }
        let manual = Rc::new(manual);
        let mut open = self.open.borrow_mut();
        open.insert(path.to_path_buf(), manual.clone());
        Ok(manual)
    }

    /// The manual with a name. One beside `near`, which refers to it, is first.
    pub fn manual(&self, name: &str, near: Option<&Manual>) -> Option<Rc<Manual>> {
        if let Some(near) = near {
            if name == near.file || name == near.short_name() {
                return self.load(&near.path).ok();
            }
            let beside = near.path.parent().and_then(|d| Self::file(d, name));
            if let Some(manual) = beside.and_then(|path| self.load(&path).ok()) {
                return Some(manual);
            }
        }
        self.find(name).iter().find_map(|path| self.load(path).ok())
    }

    /// The files that have the menu of manuals.
    fn directories(&self) -> impl Iterator<Item = Rc<Manual>> + '_ {
        self.path
            .iter()
            .filter_map(|p| Self::file(p, "dir"))
            .filter_map(|path| self.load(&path).ok())
    }

    /// The first of them as it is, which is what the reference prints.
    pub fn first_directory(&self) -> Option<Vec<u8>> {
        let manual = self.directories().next()?;
        Some(manual.printed(manual.top()))
    }

    /// One menu from all of them.
    pub fn directory(&self) -> Page {
        let mut text = b"File: dir,  Node: Top\n\n\
            The manuals on this system. Move to one with TAB, and press RET to read it.\n\
            Type q to quit, H for a list of keys, and mNAME RET to read the manual NAME.\n\n\
            * Menu:\n"
            .to_vec();
        let mut seen = std::collections::HashSet::new();
        for manual in self.directories() {
            let node = manual.printed(manual.top());
            let mut lines = node.split_inclusive(|&b| b == b'\n');
            lines.find(|line| line.len() >= 7 && line[..7].eq_ignore_ascii_case(b"* Menu:"));
            // An entry that another file has is left out, with its text.
            let mut kept = true;
            for line in lines {
                if !line.starts_with(b" ") {
                    kept = !line.starts_with(b"* ") || seen.insert(line.to_vec());
                }
                if kept {
                    text.extend_from_slice(line);
                }
            }
            if !text.ends_with(b"\n") {
                text.push(b'\n');
            }
        }
        Page::new(text, false)
    }

    pub fn has_directory(&self) -> bool {
        self.directories().next().is_some()
    }

    /// The place that a target means, in the manual that has it.
    pub fn go(&self, target: &str, from: Option<&Rc<Manual>>) -> Option<Place> {
        let (file, node) = split(target);
        let manual = match file {
            Some("dir") => {
                return Some(Place {
                    source: Source::Directory,
                    point: 0,
                })
            }
            Some(file) => self.manual(file, from.map(Rc::as_ref))?,
            None => from?.clone(),
        };
        if node.is_empty() {
            return Some(Place::node(&manual, manual.top()));
        }
        let (node, point) = manual.locate(node)?;
        Some(Place {
            source: Source::Node(manual, node),
            point,
        })
    }

    /// Follow a menu entry or a cross reference.
    pub fn follow(&self, reference: &Reference, from: Option<&Rc<Manual>>) -> Option<Place> {
        let mut place = self.go(&reference.target, from)?;
        if let Some(line) = reference.line {
            let text = place.page(self).text;
            let mut starts = text.split_inclusive(|&b| b == b'\n').map(<[u8]>::len);
            place.point = starts.by_ref().take(line.saturating_sub(1)).sum();
        }
        Some(place)
    }

    /// Follow menu entries by name. An error has the last place reached, and
    /// the word that is not there. A word alone can also name an index entry.
    pub fn walk(&self, start: Place, words: &[String]) -> Result<Place, (Place, String)> {
        let mut place = start;
        for word in words {
            let page = place.page(self);
            let mut next = entry(page.menu().collect::<Vec<_>>().into_iter(), word)
                .and_then(|r| self.follow(r, place.manual()));
            if let (None, 1, Some(manual)) = (&next, words.len(), place.manual()) {
                let entries: Vec<_> = index(manual).into_iter().map(|(r, _)| r).collect();
                next = entry(entries.iter(), word).and_then(|r| self.follow(r, Some(manual)));
            }
            match next {
                Some(next) => place = next,
                None => return Err((place, word.clone())),
            }
        }
        Ok(place)
    }

    /// The manuals that the menus name.
    pub fn manuals(&self) -> Vec<Rc<Manual>> {
        let mut found: Vec<Rc<Manual>> = Vec::new();
        for entry in self.directory().menu() {
            if let Some(manual) = split(&entry.target)
                .0
                .and_then(|file| self.manual(file, None))
            {
                if !found.iter().any(|m| m.path == manual.path) {
                    found.push(manual);
                }
            }
        }
        found
    }
}

/// The entries of a manual's indices, each with its index's name.
pub fn index(manual: &Manual) -> Vec<(Reference, String)> {
    let mut entries = Vec::new();
    for (i, node) in manual.nodes.iter().enumerate() {
        // Manuals from before the mark for an index have only the name.
        let named = node.name.to_lowercase().ends_with("index");
        let page = manual.page(i);
        if page.index || named {
            entries.extend(page.menu().map(|r| (r.clone(), node.name.clone())));
        }
    }
    entries
}

/// The node on how to run a program.
pub fn invocation(manual: &Manual, program: &str) -> Option<usize> {
    let program = program.to_lowercase();
    let names = [
        format!("invoking {program}"),
        format!("{program} invocation"),
        format!("running {program}"),
        "invocation".into(),
        "invoking".into(),
    ];
    names.iter().find_map(|name| {
        let named = |node: &crate::manual::Node| node.name.to_lowercase() == *name;
        manual.nodes.iter().position(named)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_have_a_file_and_a_node() {
        assert_eq!(split("(a)b c"), (Some("a"), "b c"));
        assert_eq!(split("(a)"), (Some("a"), ""));
        assert_eq!(split("(a) b"), (Some("a"), "b"));
        assert_eq!(split("b (c)"), (None, "b (c)"));
    }

    #[test]
    fn an_empty_name_in_the_path_is_the_default() {
        let path = |first: &[&OsStr], variable: Option<&str>| {
            let path = Library::new(first, variable.map(OsStr::new)).path;
            path.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(path(&[], None), DEFAULT);
        assert_eq!(path(&["x".as_ref()], Some("a:b:a")), ["x", "a", "b"]);
        let all = ["a", DEFAULT[0], DEFAULT[1], DEFAULT[2]];
        assert_eq!(path(&[], Some("a:")), all);
    }
}
