//! Command, manual, and source file lookup per util-linux whereis(1).
#![forbid(unsafe_code)]

use bu_diag::{Diagnostics, Reports};
use std::{
    env,
    ffi::OsString,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Usage: whereis [OPTION]... NAME...
Look for commands, documentation, and source files by basename.
  -b  Binaries only        -m  Manuals only        -s  Sources only
      Combine selectors, or start a new selection after a name.
  -B DIR...  Replace binary directories
  -M DIR...  Replace manual directories
  -S DIR...  Replace source directories
  -f  End the directory list
  -g  Match shell patterns
  -u  Show unusual results
  -l  List search directories
  -h, --help     Show this message
  -V, --version  Show the release
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Binary,
    Manual,
    Source,
}
use Kind::{Binary, Manual, Source};

impl Kind {
    fn label(self) -> &'static [u8] {
        match self {
            Binary => b"bin",
            Manual => b"man",
            Source => b"src",
        }
    }
    fn accepts(self, key: &[u8], name: &[u8]) -> bool {
        if key == name {
            return true;
        }
        if self == Binary {
            return false;
        }
        let name = if self == Source {
            name.strip_prefix(b"s.").unwrap_or(name)
        } else {
            name
        };
        if key == name {
            return true;
        }
        let Some(ext) = name.strip_prefix(key).and_then(|s| s.strip_prefix(b".")) else {
            return false;
        };
        match ext.iter().position(|&c| c == b'.') {
            None => true,
            Some(i) => {
                self == Manual
                    && matches!(
                        &ext[i + 1..],
                        b"gz" | b"bz2" | b"xz" | b"zst" | b"lzma" | b"Z"
                    )
            }
        }
    }
}

struct Directories {
    kind: Kind,
    dirs: Vec<PathBuf>,
}

impl Directories {
    fn add(&mut self, dir: impl AsRef<Path>) {
        if let Ok(path) = fs::canonicalize(dir) {
            if !self.dirs.contains(&path) && path.is_dir() {
                self.dirs.push(path)
            }
        }
    }
    fn subdirs(&mut self, base: &Path, prefix: &[u8]) {
        if let Ok(entries) = fs::read_dir(base) {
            for e in entries.flatten() {
                if e.file_name().as_bytes().starts_with(prefix) {
                    self.add(e.path())
                }
            }
        }
    }
    fn standard(kind: Kind) -> Self {
        let mut dirs = Self {
            kind,
            dirs: Vec::new(),
        };
        match kind {
            Binary => {
                for path in [
                    "/usr/bin",
                    "/bin",
                    "/usr/sbin",
                    "/sbin",
                    "/usr/lib",
                    "/lib",
                    "/etc",
                    "/usr/games",
                    "/usr/local/bin",
                    "/usr/local/sbin",
                    "/usr/local/etc",
                    "/usr/local/lib",
                    "/usr/local/games",
                    "/usr/include",
                    "/usr/local",
                    "/usr/libexec",
                    "/usr/share",
                ] {
                    dirs.add(path);
                }
                if let Some(paths) = env::var_os("PATH") {
                    for p in env::split_paths(&paths) {
                        dirs.add(if p.as_os_str().is_empty() {
                            PathBuf::from(".")
                        } else {
                            p
                        })
                    }
                }
            }
            Manual => {
                for root in [
                    "/usr/man",
                    "/usr/share/man",
                    "/usr/local/man",
                    "/usr/local/share/man",
                ] {
                    dirs.subdirs(Path::new(root), b"man");
                }
                for path in [
                    "/usr/share/info",
                    "/usr/local/info",
                    "/usr/local/share/info",
                ] {
                    dirs.add(path)
                }
                if let Some(paths) = env::var_os("MANPATH") {
                    for p in env::split_paths(&paths) {
                        dirs.add(&p);
                        dirs.subdirs(&p, b"man");
                    }
                }
            }
            Source => {
                for root in ["/usr/src", "/usr/local/src"] {
                    dirs.add(root);
                    dirs.subdirs(Path::new(root), b"");
                }
            }
        }
        dirs
    }

    fn lookup(&self, key: &[u8], glob: bool, result: &mut Vec<u8>) -> usize {
        let mut count = 0;
        for path in &self.dirs {
            let Ok(entries) = fs::read_dir(path) else {
                continue;
            };
            for file in entries.flatten() {
                let name = file.file_name();
                let found = if glob {
                    bu_walk::matches_bytes(key, name.as_bytes(), false)
                } else {
                    self.kind.accepts(key, name.as_bytes())
                };
                if found {
                    count += 1;
                    result.push(b' ');
                    result.extend_from_slice(path.as_os_str().as_bytes());
                    result.push(b'/');
                    result.extend_from_slice(name.as_bytes());
                }
            }
        }
        count
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("whereis");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args = argv.skip(1).peekable();
    let mut search = [Binary, Manual, Source].map(Directories::standard);
    let mut selected = [false; 3];
    let mut after_name = false;
    let mut glob = false;
    let mut unusual = false;
    let mut list = false;
    let mut literal = false;
    let mut reports = Reports::default();

    // Directory overrides and class selectors apply only to later operands.
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if !literal && bytes.starts_with(b"-") && bytes.len() > 1 {
            match bytes {
                b"--" => {
                    literal = true;
                    continue;
                }
                b"--help" => return diag.help(HELP, 0),
                b"--version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
                _ => {}
            }
            for (at, &opt) in bytes.iter().enumerate().skip(1) {
                match opt {
                    b'h' => return diag.help(HELP, 0),
                    b'V' => return diag.version(env!("CARGO_PKG_VERSION"), 0),
                    b'g' => glob = true,
                    b'u' => unusual = true,
                    b'l' => list = true,
                    b'f' => {}
                    b'b' | b'm' | b's' => {
                        if after_name {
                            selected.fill(false);
                            after_name = false;
                        }
                        selected[match opt {
                            b'b' => 0,
                            b'm' => 1,
                            _ => 2,
                        }] = true;
                    }
                    b'B' | b'M' | b'S' => {
                        let set = &mut search[match opt {
                            b'B' => 0,
                            b'M' => 1,
                            _ => 2,
                        }];
                        set.dirs.clear();
                        while let Some(dir) = args.next_if(|arg| !arg.as_bytes().starts_with(b"-"))
                        {
                            set.add(dir);
                        }
                        // A directory list runs to -f; the reference refuses
                        // one that runs to the end of the arguments.
                        if args.peek().is_none() && !bytes[at + 1..].contains(&b'f') {
                            return diag.error("option -f is missing", 1);
                        }
                    }
                    _ => return diag.usage("bad usage", 1),
                }
            }
            continue;
        }
        after_name = true;
        let key = bytes.rsplit(|&b| b == b'/').next().unwrap_or_default();
        let mut result = key.to_vec();
        result.push(b':');
        let mut count = 0;
        let mut normal = true;
        for (set, enabled) in search.iter().zip(selected) {
            if enabled || !selected.contains(&true) {
                let found = set.lookup(key, glob, &mut result);
                count += found;
                normal &= found == 1;
            }
        }
        if !unusual || (count > 0 && !normal) {
            reports.bytes(&[&result, b"\n"]);
        }
    }
    if list {
        for set in search {
            for path in set.dirs {
                reports.bytes(&[set.kind.label(), b": ", path.as_os_str().as_bytes(), b"\n"]);
            }
        }
    } else if !after_name {
        return diag.usage("not enough arguments", 1);
    }
    reports.finish(&diag, ExitCode::SUCCESS)
}
