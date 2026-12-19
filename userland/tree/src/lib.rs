#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_walk::{Disk, FileSystem};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Usage: tree [OPTION]... [DIRECTORY]...
Draw a UTF-8 hierarchy and summarize the visible entries.
  -L N          Stop at level N, counting children of each root as level 1
  -a            Include hidden names
  -d            Show directories only
  -f            Prefix each name with its path from the command line
  -h            Show sizes in powers of 1024
  -I PATTERN    Skip matching names (separate alternatives with |)
  --dirsfirst   Sort directories ahead of other entries
  --help        Show this guide
  --version     Print the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("level", Some('L'), Arg::Required),
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("directories", Some('d'), Arg::Flag),
    Spec::new("full", Some('f'), Arg::Flag),
    Spec::new("human-readable", Some('h'), Arg::Flag),
    Spec::new("ignore", Some('I'), Arg::Required),
    Spec::new("dirsfirst", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
#[derive(Default)]
struct Tree {
    level: Option<usize>,
    all: bool,
    directories: bool,
    full: bool,
    sizes: bool,
    dirs_first: bool,
    ignore: Vec<OsString>,
    dirs: usize,
    files: usize,
    errors: usize,
}
struct Entry {
    path: PathBuf,
    meta: fs::Metadata,
    directory: bool,
    last: bool,
    depth: usize,
}

impl Tree {
    fn children(&self, path: &Path, depth: usize) -> io::Result<Vec<Entry>> {
        Ok(self.entries(Disk.children(path)?, depth))
    }

    fn entries(&self, children: Vec<PathBuf>, depth: usize) -> Vec<Entry> {
        let mut entries = Vec::new();
        for child in children {
            let name = child.file_name().unwrap_or_default();
            if !self.all && name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            // A name may disappear between read_dir and lstat.
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            let directory = meta.is_dir() || (meta.is_symlink() && child.is_dir());
            if self.directories && !directory {
                continue;
            }
            if self
                .ignore
                .iter()
                .any(|pattern| match pattern.as_bytes().strip_suffix(b"/") {
                    Some(p) => directory && bu_walk::matches(OsStr::from_bytes(p), name),
                    None => bu_walk::matches(pattern, name),
                })
            {
                continue;
            }
            entries.push(Entry {
                path: child,
                directory,
                meta,
                last: false,
                depth,
            });
        }
        entries.sort_unstable_by(|a, b| {
            let first = |e: &Entry| self.dirs_first && e.directory;
            first(b).cmp(&first(a)).then_with(|| a.path.cmp(&b.path))
        });
        if let Some(last) = entries.last_mut() {
            last.last = true;
        }
        entries
    }

    fn draw(&mut self, out: &mut impl Write, root: &Path) -> io::Result<()> {
        let Ok(meta) = fs::metadata(root) else {
            self.errors += 1;
            out.write_all(root.as_os_str().as_encoded_bytes())?;
            return writeln!(out, "  [error opening dir]");
        };
        let mut stack = vec![Entry {
            path: root.to_owned(),
            directory: meta.is_dir(),
            meta,
            last: true,
            depth: 0,
        }];
        let mut prefix = String::new();
        let mut lengths = vec![0];
        while let Some(Entry {
            path,
            directory,
            meta,
            last,
            depth,
        }) = stack.pop()
        {
            prefix.truncate(lengths[depth]);
            lengths.truncate(depth + 1);
            if depth != 0 {
                write!(out, "{prefix}{} ", if last { "└──" } else { "├──" })?;
                prefix.push_str(if last { "    " } else { "│\u{a0}\u{a0} " });
            }
            if self.sizes {
                write!(
                    out,
                    "[{:>4}]  ",
                    bu_human::Scale::Iec.format(meta.len().into())
                )?;
            }
            let name = if self.full || depth == 0 {
                path.as_os_str()
            } else {
                path.file_name().unwrap_or_default()
            };
            out.write_all(name.as_encoded_bytes())?;
            if directory {
                self.dirs += 1;
            } else {
                self.files += 1;
            }
            // Classify directory links by target, but never descend through them.
            if meta.is_dir() {
                if self.level != Some(depth) {
                    match self.children(&path, depth + 1) {
                        Ok(entries) => {
                            if depth == 0 && entries.is_empty() {
                                self.dirs -= 1;
                            }
                            lengths.push(prefix.len());
                            stack.extend(entries.into_iter().rev());
                        }
                        Err(_) => {
                            self.errors += 1;
                            write!(out, "  [error opening dir]")?;
                        }
                    }
                }
            } else {
                if depth == 0 {
                    write!(out, "  [error opening dir]")?;
                }
                if meta.is_symlink() {
                    if let Ok(target) = fs::read_link(&path) {
                        out.write_all(b" -> ")?;
                        out.write_all(target.as_os_str().as_encoded_bytes())?;
                    }
                }
            }
            writeln!(out)?;
        }
        Ok(())
    }
    fn summary(&self, out: &mut impl Write) -> io::Result<()> {
        write!(
            out,
            "\n{} {}",
            self.dirs,
            if self.dirs == 1 {
                "directory"
            } else {
                "directories"
            }
        )?;
        if !self.directories {
            write!(
                out,
                ", {} file{}",
                self.files,
                if self.files == 1 { "" } else { "s" }
            )?;
        }
        writeln!(out)
    }
}

#[test]
fn vanished_child_keeps_siblings() {
    let children = vec!["Cargo.toml/gone".into(), "src".into()];
    let entries = Tree::default().entries(children, 1);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path, Path::new("src"));
    assert!(entries[0].last);
}

#[test]
fn directory_links_and_empty_roots() {
    let root = std::env::temp_dir().join(format!("tree-links-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("real")).unwrap();
    std::os::unix::fs::symlink("real", root.join("alias")).unwrap();
    fs::write(root.join("a"), []).unwrap();
    let mut tree = Tree {
        dirs_first: true,
        ..Tree::default()
    };
    let mut out = Vec::new();
    tree.draw(&mut out, &root).unwrap();
    let mut dirs = Tree {
        directories: true,
        ..Tree::default()
    };
    dirs.draw(&mut Vec::new(), &root).unwrap();
    let mut empty = Tree::default();
    empty.draw(&mut Vec::new(), &root.join("real")).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert_eq!((tree.dirs, tree.files, dirs.dirs, empty.dirs), (3, 1, 3, 0));
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("├── alias -> real\n├── real\n└── a"));
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tree");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let mut parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    let mut tree = Tree::default();
    for opt in parsed.options {
        let raw = opt.value.unwrap_or_default();
        match opt.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            "all" => tree.all = true,
            "directories" => tree.directories = true,
            "full" => tree.full = true,
            "human-readable" => tree.sizes = true,
            "dirsfirst" => tree.dirs_first = true,
            "ignore" => tree.ignore.extend(
                raw.as_bytes()
                    .split(|&b| b == b'|')
                    .map(|p| OsStr::from_bytes(p).to_owned()),
            ),
            "level" => {
                tree.level = raw
                    .to_str()
                    .and_then(|v| v.parse().ok())
                    .filter(|n| *n != 0);
                if tree.level.is_none() {
                    return diag.error("Invalid level, must be greater than 0.", 1);
                }
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        parsed.operands.push(OsStr::new("."));
    }
    let result = bu_io::stdout(|out| {
        for name in parsed.operands {
            tree.draw(out, Path::new(name))?;
        }
        tree.summary(out)
    });
    diag.finish(result, if tree.errors == 0 { 0 } else { 2 })
}
