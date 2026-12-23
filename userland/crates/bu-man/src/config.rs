//! The search path for manual pages, and where each hierarchy's index and
//! formatted pages are kept: manpath(5) and the MANPATH and PATH variables.
use crate::command;
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs, io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub const SYSTEM: &str = "/etc/manpath.config";

/// Used when a system has no configuration file.
const DEFAULTS: &str = "\
MANDATORY_MANPATH /usr/share/man
MANDATORY_MANPATH /usr/local/share/man
MANPATH_MAP /bin /usr/share/man
MANPATH_MAP /usr/bin /usr/share/man
MANPATH_MAP /sbin /usr/share/man
MANPATH_MAP /usr/sbin /usr/share/man
MANPATH_MAP /usr/local/bin /usr/local/share/man
MANPATH_MAP /usr/local/sbin /usr/local/share/man
MANDB_MAP /usr/share/man /var/cache/man
MANDB_MAP /usr/local/share/man /var/cache/man/local
";

#[derive(Debug)]
struct CatDirectory {
    pages: PathBuf,
    cache: PathBuf,
    system: bool,
}

#[derive(Debug, Default)]
pub struct Config {
    mandatory: Vec<PathBuf>,
    maps: Vec<(PathBuf, PathBuf)>,
    caches: Vec<CatDirectory>,
    pub sections: Vec<String>,
    /// The files read and what they set, for --debug.
    pub trace: String,
}

/// A configuration line that means nothing.
#[derive(Debug)]
pub struct BadLine(pub Vec<u8>);

impl Config {
    /// The user's file (`-C FILE`, else ~/.manpath) and then the system's. A
    /// missing file is not an error.
    pub fn load(user: Option<&OsStr>) -> Result<Self, BadLine> {
        let user = match user {
            Some(file) => Some(PathBuf::from(file)),
            None => env::var_os("HOME").map(|home| Path::new(&home).join(".manpath")),
        };
        Self::from_files(user.as_deref(), Path::new(SYSTEM))
    }

    pub fn from_files(user: Option<&Path>, system: &Path) -> Result<Self, BadLine> {
        let mut config = Self::default();
        if let Some(text) = user.and_then(|path| fs::read(path).ok()) {
            config.add(&text, false, user.unwrap())?;
        }
        match fs::read(system) {
            Ok(text) => config.add(&text, true, system)?,
            Err(_) => config.add(DEFAULTS.as_bytes(), true, system)?,
        }
        Ok(config)
    }

    /// `load`, or the exit status after the message a bad file gets.
    pub fn read(name: &str, user: Option<&OsStr>) -> Result<Self, std::process::ExitCode> {
        Self::load(user).map_err(|BadLine(line)| {
            command::report(
                name,
                &command::message(&[b"can't parse directory list `", &line, b"\n'"]),
            );
            command::report(
                name,
                format!("can't make sense of the manpath configuration file {SYSTEM}").as_bytes(),
            );
            std::process::ExitCode::FAILURE
        })
    }

    fn add(&mut self, text: &[u8], system: bool, file: &Path) -> Result<(), BadLine> {
        let _ = writeln!(self.trace, "From the config file {}:", file.display());
        for line in text.split(|&b| b == b'\n') {
            let mut words = line
                .split(u8::is_ascii_whitespace)
                .filter(|w| !w.is_empty())
                .map(|w| Path::new(OsStr::from_bytes(w)).to_owned());
            let Some(key) = words.next() else {
                continue;
            };
            let bad = || BadLine(line.to_vec());
            let trace = &mut self.trace;
            match key.as_os_str().as_bytes() {
                [b'#', ..] => (),
                b"MANDATORY_MANPATH" => {
                    let pages = words.next().ok_or_else(bad)?;
                    let _ = writeln!(trace, "  Mandatory mandir `{}'.", pages.display());
                    self.mandatory.push(pages);
                }
                b"MANPATH_MAP" => {
                    let bin = words.next().ok_or_else(bad)?;
                    let pages = words.next().ok_or_else(bad)?;
                    let _ = writeln!(
                        trace,
                        "  Path `{}' mapped to mandir `{}'.",
                        bin.display(),
                        pages.display()
                    );
                    self.maps.push((bin, pages));
                }
                b"MANDB_MAP" => {
                    let pages = words.next().ok_or_else(bad)?;
                    let cache = words.next().unwrap_or_else(|| pages.clone());
                    let _ = writeln!(
                        trace,
                        "  {} mandir `{}', catdir `{}'.",
                        if system { "Global" } else { "User" },
                        pages.display(),
                        cache.display()
                    );
                    self.caches.push(CatDirectory {
                        pages,
                        cache,
                        system,
                    });
                }
                b"DEFINE" => {
                    words.next().ok_or_else(bad)?;
                }
                b"SECTION" | b"SECTIONS" => {
                    self.sections = words.map(|w| w.to_string_lossy().into_owned()).collect();
                }
                b"MINCATWIDTH" | b"MAXCATWIDTH" | b"CATWIDTH" => (),
                other if other.starts_with(b"NO") => (),
                _ => return Err(bad()),
            }
        }
        Ok(())
    }

    /// The MANDB_MAP line for a hierarchy, and its cache directory. One in
    /// another, such as a language's, has its place in that one's cache.
    fn mapped(&self, pages: &Path) -> Option<(&CatDirectory, PathBuf)> {
        let find = |pages: &Path| self.caches.iter().find(|c| c.pages == pages);
        if let Some(found) = find(pages) {
            return Some((found, found.cache.clone()));
        }
        let name = pages
            .file_name()
            .filter(|name| !name.as_bytes().starts_with(b"man"))?;
        let found = find(pages.parent()?)?;
        Some((found, found.cache.join(name)))
    }

    /// Where the index and formatted pages of a hierarchy are kept: as
    /// MANDB_MAP says, else in the hierarchy itself.
    pub fn cache(&self, pages: &Path) -> PathBuf {
        self.mapped(pages)
            .map_or_else(|| pages.to_owned(), |(_, cache)| cache)
    }

    /// Whether the system's configuration owns the hierarchy's index.
    pub fn is_system(&self, pages: &Path) -> bool {
        self.mapped(pages).is_some_and(|(found, _)| found.system)
    }

    /// Every hierarchy either file names in MANDB_MAP.
    pub fn global(&self) -> Vec<PathBuf> {
        self.caches.iter().map(|c| c.pages.clone()).collect()
    }

    /// The hierarchies for each directory of PATH, and then the mandatory
    /// ones. An unmapped directory's pages may be beside or inside it.
    pub fn derived(&self, path: Option<&OsStr>) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = Vec::new();
        let mut add = |pages: PathBuf| {
            if !found.contains(&pages) && pages.is_dir() {
                found.push(pages);
            }
        };
        for bin in path.map(env::split_paths).into_iter().flatten() {
            if bin.as_os_str().is_empty() {
                continue;
            }
            // Path comparison ignores a trailing slash.
            let mut mapped = self.maps.iter().filter(|(b, _)| *b == bin).peekable();
            if mapped.peek().is_some() {
                mapped.for_each(|(_, pages)| add(pages.clone()));
                continue;
            }
            let beside = bin.parent().unwrap_or(&bin);
            for (base, pages) in [
                (beside, "man"),
                (&bin, "man"),
                (beside, "share/man"),
                (&bin, "share/man"),
            ] {
                add(base.join(pages));
            }
        }
        self.mandatory.iter().cloned().for_each(add);
        found
    }
}

/// How MANPATH combined with the configured path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combined {
    Ignoring,
    Prepending,
    Appending,
    Inserting,
}

impl Combined {
    pub fn warning(self) -> String {
        let word = match self {
            Self::Ignoring => "ignoring",
            Self::Prepending => "prepending",
            Self::Appending => "appending",
            Self::Inserting => "inserting",
        };
        format!("warning: $MANPATH set, {word} {SYSTEM}")
    }
}

/// The search path: MANPATH, with the configured path in place of an empty
/// first, last, or middle element, or the configured path alone.
pub fn search_path(
    config: &Config,
    manpath: Option<&OsStr>,
    path: Option<&OsStr>,
) -> (Vec<PathBuf>, Option<Combined>) {
    let Some(manpath) = manpath.filter(|v| !v.is_empty()) else {
        return (config.derived(path), None);
    };
    let text = manpath.as_bytes();
    let how = if text.starts_with(b":") {
        Combined::Prepending
    } else if text.ends_with(b":") {
        Combined::Appending
    } else if text.windows(2).any(|w| w == b"::") {
        Combined::Inserting
    } else {
        return (split(manpath), Some(Combined::Ignoring));
    };
    let mut list = Vec::new();
    let mut inserted = false;
    for element in text.split(|&b| b == b':') {
        if !element.is_empty() {
            list.push(PathBuf::from(OsStr::from_bytes(element)));
        } else if !inserted {
            inserted = true;
            list.extend(config.derived(path));
        }
    }
    (list, Some(how))
}

/// The nonempty elements of a colon-separated list of hierarchies.
pub fn split(list: &OsStr) -> Vec<PathBuf> {
    env::split_paths(list)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// The hierarchies of other systems (`-m`), each in a directory named for the
/// system inside every hierarchy. The name `man` stands for this system, and
/// so does a list without any that exists.
pub fn systems(paths: &[PathBuf], systems: &OsStr) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        for name in systems
            .as_bytes()
            .split(|b| matches!(b, b',' | b':'))
            .filter(|n| !n.is_empty())
        {
            if name == b"man" {
                out.push(path.clone());
            } else {
                let other = path.join(OsStr::from_bytes(name));
                if other.is_dir() {
                    out.push(other);
                }
            }
        }
    }
    if out.is_empty() {
        out.extend_from_slice(paths);
    }
    out
}

/// Put each hierarchy's directories for these locales' languages before it,
/// the most specific of each first: fr_FR.UTF-8, fr_FR, fr.UTF-8, fr.
pub fn localized(paths: Vec<PathBuf>, locales: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        for locale in locales {
            for directory in translations(&path, locale) {
                if !out.contains(&directory) {
                    out.push(directory);
                }
            }
        }
        out.push(path);
    }
    out
}

fn translations(path: &Path, locale: &str) -> Vec<PathBuf> {
    let locale = locale.split('@').next().unwrap_or_default();
    let locale = locale.split('.').next().unwrap_or_default();
    let (language, territory) = locale.split_once('_').unwrap_or((locale, ""));
    if matches!(language, "" | "C" | "POSIX") {
        return vec![];
    }
    let mut names: Vec<(bool, bool, String)> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| {
            let base = name.split('.').next()?;
            let (l, t) = base.split_once('_').unwrap_or((base, ""));
            (l == language && (t.is_empty() || t == territory))
                .then(|| (t.is_empty(), !name.contains('.'), name.clone()))
        })
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|(_, _, name)| path.join(name))
        .collect()
}

/// The locale for messages and pages, as setlocale(3) picks it, after the
/// languages that LANGUAGE prefers. LANGUAGE has no effect in the C locale.
pub fn locales() -> Vec<String> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(env::var_os)
        .find(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    if matches!(locale.split('.').next(), Some("" | "C" | "POSIX")) {
        return vec![];
    }
    let preferred = env::var("LANGUAGE").unwrap_or_default();
    let mut out: Vec<String> = preferred
        .split(':')
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    out.push(locale);
    out
}

/// Whether two names lead to the same directory.
pub fn same(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Join with colons, as manpath prints a list.
pub fn join(paths: &[PathBuf]) -> Vec<u8> {
    paths
        .iter()
        .map(|p| p.as_os_str().as_bytes())
        .collect::<Vec<_>>()
        .join(&b':')
}

/// An absolute name for `path`, keeping its spelling, so that a relative one
/// reads as given after the current directory.
pub fn absolute(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    let mut name = env::current_dir()?.into_os_string().into_vec();
    name.push(b'/');
    name.extend_from_slice(path.as_os_str().as_bytes());
    Ok(OsString::from_vec(name).into())
}
