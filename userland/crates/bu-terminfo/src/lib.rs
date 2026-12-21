//! Capability identifiers and order follow the terminfo(5) tables.
//! Values, aliases, search paths, and descriptions remain byte strings.
#![forbid(unsafe_code)]
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::OnceLock,
};
mod binary;
mod source;
mod tools;
pub use source::unpadded;
pub use tools::command;

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Entry {
    names: Vec<u8>,
    caps: BTreeMap<Vec<u8>, Value>,
    uses: Vec<Vec<u8>>,
    cancel: Vec<Vec<u8>>,
}
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Flag,
    Number(i32),
    Text(Vec<u8>),
}
impl Value {
    fn kind(&self) -> usize {
        match self {
            Self::Flag => 0,
            Self::Number(_) => 1,
            Self::Text(_) => 2,
        }
    }
}
struct Name {
    kind: usize,
    index: usize,
    short: &'static [u8],
    cap: &'static [u8],
    long: &'static [u8],
}
fn catalog() -> &'static [Name] {
    static TABLE: OnceLock<Vec<Name>> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_str!("names.tsv")
            .lines()
            .map(|row| {
                let f: Vec<_> = row.split('\t').collect();
                Name {
                    kind: match f[0] {
                        "flag" => 0,
                        "num" => 1,
                        _ => 2,
                    },
                    index: f[1].parse().unwrap(),
                    short: f[2].as_bytes(),
                    cap: f[3].as_bytes(),
                    long: f[4].as_bytes(),
                }
            })
            .collect()
    })
}
fn find(key: &[u8]) -> Option<&'static Name> {
    catalog().iter().find(|s| s.short == key)
}
fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid terminal description")
}
fn roots() -> Vec<PathBuf> {
    env::var_os("TERMINFO")
        .map(PathBuf::from)
        .into_iter()
        .chain(env::var_os("HOME").map(|h| PathBuf::from(h).join(".terminfo")))
        .chain(
            env::var_os("TERMINFO_DIRS")
                .iter()
                .flat_map(env::split_paths)
                .filter(|p| !p.as_os_str().is_empty()),
        )
        .chain(["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"].map(PathBuf::from))
        .collect()
}
fn safe(n: &[u8]) -> io::Result<()> {
    if n.is_empty() || n[0] == b'.' || n.contains(&b'/') || n.contains(&0) {
        Err(bad())
    } else {
        Ok(())
    }
}
fn unknown() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "unknown terminal type")
}
/// A name that cannot be a database file (empty, hidden, or with a slash)
/// names no terminal, so it is reported as unknown like any other.
fn lookup(n: &[u8], root: Option<&Path>) -> io::Result<(Entry, PathBuf)> {
    safe(n).map_err(|_| unknown())?;
    for base in root.map_or_else(roots, |p| vec![p.to_owned()]) {
        for dir in [
            OsStr::from_bytes(&n[..1]).to_owned(),
            format!("{:02x}", n[0]).into(),
        ] {
            let p = base.join(dir).join(OsStr::from_bytes(n));
            match fs::read(&p) {
                Ok(b) => return Ok((Entry::decode(&b)?, p)),
                // A system database can be outside the process's readable
                // tree. Continue searching unless the caller selected this
                // directory explicitly with -A or -B.
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || (root.is_none() && e.kind() == io::ErrorKind::PermissionDenied) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Err(unknown())
}
impl Entry {
    fn id(&self) -> &[u8] {
        self.names.split(|&c| c == b'|').next().unwrap()
    }
    fn aliases(&self) -> impl Iterator<Item = &[u8]> {
        let mut parts = self.names.split(|&c| c == b'|');
        if self.names.contains(&b'|') {
            parts.next_back();
        }
        parts
    }
    pub fn load(term: &OsStr) -> io::Result<Self> {
        match lookup(term.as_bytes(), None) {
            Ok((e, _)) => Ok(e),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let Some(name) = term.to_str() else {
                    return Err(e);
                };
                let Some(builtin) = bu_screen::entry(name) else {
                    return Err(e);
                };
                let mut entry = Self {
                    names: [term.as_bytes(), builtin.name.as_bytes()].join(&b'|'),
                    ..Self::default()
                };
                entry.caps.insert(b"cols".to_vec(), Value::Number(80));
                entry.caps.insert(b"am".to_vec(), Value::Flag);
                if name != "dumb" {
                    for k in catalog() {
                        let code = std::str::from_utf8(k.short).unwrap();
                        if let Some((_, _, v)) = bu_screen::capability(code, b"\x1b[H\x1b[2J") {
                            if let Some(t) = bu_screen::template(name, code, v) {
                                entry.caps.insert(k.short.to_vec(), Value::Text(t.to_vec()));
                            }
                        }
                    }
                    for (k, v) in [
                        ("tbc", "\x1b[3g"),
                        ("hts", "\x1bH"),
                        ("cr", "\r"),
                        ("rs1", "\x1bc"),
                        ("blink", "\x1b[5m"),
                    ] {
                        entry
                            .caps
                            .insert(k.as_bytes().to_vec(), Value::Text(v.as_bytes().to_vec()));
                    }
                }
                Ok(entry)
            }
            Err(e) => Err(e),
        }
    }
    pub fn text(&self, key: &str) -> Option<&[u8]> {
        match self.caps.get(key.as_bytes())? {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn columns(&self) -> usize {
        match self.caps.get(b"cols".as_slice()) {
            Some(Value::Number(n)) if *n > 0 => *n as usize,
            _ => 80,
        }
    }
}
