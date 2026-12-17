//! A byte-safe listing of the requested outputs, after the child has exited.
use crate::{Case, Fields, Json, MAX_OUTPUT};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileTypeExt, MetadataExt},
};
use std::path::{Path, PathBuf};

pub(super) fn parse(fields: &mut Fields) -> Result<BTreeMap<PathBuf, bool>, String> {
    let mut roots = BTreeMap::new();
    if !fields.0.contains_key("tree") {
        return Ok(roots);
    }
    for entry in fields.array("tree")? {
        let (path, time) = match entry {
            Json::Object(map) if map.contains_key("path") => {
                let mut item = Fields(map);
                let pair = (item.native("path")?, item.boolean("mtime")?);
                item.finish()?;
                pair
            }
            value => (crate::native("tree path", value)?, false),
        };
        if path
            .as_bytes()
            .split(|b| *b == b'/')
            .any(|part| matches!(part, b"" | b"." | b".."))
            || roots.insert(PathBuf::from(path), time).is_some()
        {
            return Err("invalid or duplicate output path".into());
        }
    }
    if roots.is_empty() {
        return Err("empty output tree".into());
    }
    Ok(roots)
}

fn hex(data: &[u8]) -> String {
    let mut text = String::with_capacity(2 * data.len());
    for byte in data {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut digest = bu_hash::new("sha256", None).unwrap();
    let mut file = File::open(path)?;
    let mut buffer = [0; 16384];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(hex(&digest.finish()));
        }
        digest.update(&buffer[..n]);
    }
}

fn owner(value: u32, local: u32) -> String {
    if value == local {
        "self".into()
    } else {
        value.to_string()
    }
}

struct Listing<'a> {
    root: &'a Path,
    local: Metadata,
    text: String,
    links: BTreeMap<(u64, u64), String>,
}

impl Listing<'_> {
    fn visit(&mut self, name: &Path, time: bool) -> io::Result<()> {
        let path = self.root.join(name);
        let key = hex(name.as_os_str().as_bytes());
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                writeln!(self.text, "{key} missing").unwrap();
                return self.check_size();
            }
            Err(e) => return Err(e),
        };
        let ty = metadata.file_type();
        let mut target = "-".to_string();
        let mut digest = "-".to_string();
        let kind = if ty.is_file() {
            digest = sha256(&path)?;
            if metadata.nlink() > 1 {
                let first = self
                    .links
                    .entry((metadata.dev(), metadata.ino()))
                    .or_insert_with(|| key.clone());
                if *first != key {
                    target = first.clone();
                }
            }
            "file"
        } else if ty.is_symlink() {
            target = hex(fs::read_link(&path)?.as_os_str().as_bytes());
            "symlink"
        } else if ty.is_dir() {
            "dir"
        } else if ty.is_fifo() {
            "fifo"
        } else if ty.is_socket() {
            "socket"
        } else if ty.is_char_device() {
            "char"
        } else if ty.is_block_device() {
            "block"
        } else {
            return Err(io::Error::other("unknown output type"));
        };
        // Directory st_size describes the filesystem's own directory encoding.
        let size = if ty.is_dir() { 0 } else { metadata.len() };
        let mode = metadata.mode() & 0o7777;
        let uid = owner(metadata.uid(), self.local.uid());
        let gid = owner(metadata.gid(), self.local.gid());
        let stamp = if time {
            metadata.mtime().to_string()
        } else {
            "-".into()
        };
        writeln!(
            self.text,
            "{key} {kind} {mode:04o} {uid}:{gid} {size} {target} {stamp} {digest}"
        )
        .unwrap();
        self.check_size()?;
        if ty.is_dir() {
            let mut names = Vec::new();
            let mut bytes = 0;
            for entry in fs::read_dir(path)? {
                let child = entry?.file_name();
                bytes += child.as_bytes().len() + 1;
                if bytes > MAX_OUTPUT {
                    return Err(io::Error::other("output tree too large"));
                }
                names.push(child);
            }
            names.sort();
            for child in names {
                self.visit(&name.join(child), time)?;
            }
        }
        Ok(())
    }

    fn check_size(&self) -> io::Result<()> {
        if self.text.len() > MAX_OUTPUT {
            return Err(io::Error::other("tree exceeds 1 MiB"));
        }
        Ok(())
    }
}

impl Case {
    pub fn record_tree(&self, root: &Path) -> io::Result<Vec<u8>> {
        let local = fs::symlink_metadata(root)?;
        if !local.is_dir() {
            return Err(io::Error::other("invalid scratch root"));
        }
        let mut listing = Listing {
            root,
            local,
            text: String::new(),
            links: BTreeMap::new(),
        };
        for (name, time) in &self.tree {
            // lstat each ancestor in order, since lstat of the leaf alone
            // would follow intermediate links.
            let mut parent = root.to_owned();
            for part in name.parent().unwrap().components() {
                parent.push(part);
                match fs::symlink_metadata(&parent) {
                    Ok(m) if m.is_dir() => (),
                    Ok(_) => return Err(io::Error::other("unsafe output ancestor")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e),
                }
            }
            listing.visit(name, *time)?;
        }
        Ok(listing.text.into_bytes())
    }
}
