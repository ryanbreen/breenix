#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::BufRead;
use std::process::ExitCode;
const HELP: &str = "Usage: rm [OPTION]... FILE...
Remove directory entries. Links are removed without traversing their targets.
  -f --force  Ignore missing files   -d --dir  Allow empty directories
  -i  Ask for each removal   -I  Ask once for recursion or more than three files
  --interactive[=always|once|never]  Choose when to prompt
  -r -R --recursive  Remove trees   -v --verbose  Report removals
  --one-file-system  Stay on the operand device
  --preserve-root[=all]  Protect / and optionally mount points
  --no-preserve-root  Disable root protection
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("interactive", None, Arg::Optional),
    Spec::short_only("always", 'i'),
    Spec::short_only("once", 'I'),
    Spec::new("recursive", Some('r'), Arg::Flag),
    Spec::new("", Some('R'), Arg::Flag),
    Spec::new("dir", Some('d'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("preserve-root", None, Arg::Optional),
    Spec::new("no-preserve-root", None, Arg::Flag),
    Spec::new("one-file-system", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "rm";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    let mut preserve_root = true;
    let mut one_file_system = false;
    let mut all = false;
    let mut recursive = false;
    let mut dir = false;
    let mut verbose = false;
    let mut ask = "default";
    for o in parsed.options {
        match o.name {
            "force" => ask = "force",
            "always" => ask = "always",
            "once" => ask = "once",
            "interactive" => {
                ask = match o.value.map(OsStr::as_encoded_bytes) {
                    None | Some(b"always" | b"yes") => "always",
                    Some(b"once") => "once",
                    Some(b"never" | b"no" | b"none") if ask == "force" => "force",
                    Some(b"never" | b"no" | b"none") => "never",
                    Some(s) => {
                        let s = bu_quote::locale(OsStr::from_bytes(s));
                        return diag.usage(format!("invalid argument {s} for ‘--interactive’"), 1);
                    }
                }
            }
            "recursive" | "" => recursive = true,
            "dir" => dir = true,
            "verbose" => verbose = true,
            "one-file-system" => one_file_system = true,
            "preserve-root" => {
                preserve_root = true;
                all = o.value.is_some();
                if all && o.value != Some(OsStr::new("all")) {
                    return diag.usage("invalid argument to --preserve-root", 1);
                }
            }
            "no-preserve-root" => {
                if !args
                    .iter()
                    .take_while(|a| *a != "--")
                    .any(|a| a == "--no-preserve-root")
                {
                    return diag.error("you may not abbreviate the --no-preserve-root option", 1);
                }
                preserve_root = false;
                all = false
            }
            _ => {}
        }
    }
    let force = ask == "force";
    if files.is_empty() && !force {
        return diag.usage("missing operand", 1);
    }
    if ask == "once" && (recursive || files.len() > 3) {
        let plural = if files.len() == 1 { "" } else { "s" };
        let how = if recursive { " recursively" } else { "" };
        if !confirm(format!("remove {} argument{plural}{how}", files.len())) {
            return ExitCode::SUCCESS;
        }
    }
    let root = if preserve_root {
        match fs::metadata("/") {
            Ok(m) => Some((m.dev(), m.ino())),
            Err(e) => return diag.error(failure(Path::new("/"), &e), 1),
        }
    } else {
        None
    };
    let mut remover = Remover {
        diag: Diagnostics(name),
        ask,
        guard: matches!(ask, "default" | "once") && bu_sys::isatty_fd(0),
        recursive,
        dir,
        verbose,
        one_file_system,
        root,
        failed: false,
        reports: Default::default(),
    };
    let mut status = ExitCode::SUCCESS;
    for arg in files {
        let bytes = arg.as_bytes();
        let end = bytes
            .iter()
            .rposition(|&b| b != b'/')
            .map_or(bytes.len(), |i| i + 1);
        let path = Path::new(OsStr::from_bytes(&bytes[..end]));
        if matches!(
            path.as_os_str().as_bytes().rsplit(|&b| b == b'/').next(),
            Some(b"." | b"..")
        ) {
            status = diag.error(
                format!(
                    "refusing to remove '.' or '..' directory: skipping {}",
                    quote(path)
                ),
                1,
            );
            continue;
        }
        if end < bytes.len() {
            let error = match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => None,
                Ok(_) => Some(io::Error::from_raw_os_error(20)),
                Err(e) if force && e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => Some(e),
            };
            if let Some(e) = error {
                status = diag.error(failure(Path::new(arg), &e), 1);
                continue;
            }
        }
        if all && recursive && path.file_name().is_some() {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if let Ok(m) = path.symlink_metadata() {
                if !parent.metadata().is_ok_and(|p| p.dev() == m.dev()) {
                    status = diag.error(
                        format!(
                            "skipping {}, since it is on a different device",
                            quote(path)
                        ),
                        1,
                    );
                    continue;
                }
            }
        }
        remover.operand(path);
    }
    remover.reports.finish(
        &diag,
        if remover.failed {
            ExitCode::FAILURE
        } else {
            status
        },
    )
}
use bu_sys::{directory_names, Entry, Status};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};
fn quote(p: &Path) -> String {
    bu_quote::diagnostic(p)
}
fn confirm(question: String) -> bool {
    let mut answer = Vec::new();
    write!(io::stderr().lock(), "rm: {question}? ").is_ok()
        && io::stdin().lock().read_until(b'\n', &mut answer).is_ok()
        && matches!(answer.first(), Some(b'y' | b'Y'))
}
struct Remover<'a> {
    diag: Diagnostics<'a>,
    ask: &'a str,
    /// Ask before removing a write-protected entry.
    guard: bool,
    recursive: bool,
    dir: bool,
    verbose: bool,
    one_file_system: bool,
    root: Option<(u64, u64)>,
    failed: bool,
    reports: bu_diag::Reports,
}
/// A directory whose entries are being removed.
struct Level {
    path_len: usize,
    status: Status,
    names: std::vec::IntoIter<OsString>,
    /// An entry stays, so the directory must too.
    kept: bool,
}
enum Visit {
    Removed,
    Kept,
    Descend(File, Box<Level>),
}
/// Below the operand, address an entry by name in its open parent.
fn entry<'a>(parent: Option<&'a File>, path: &'a Path) -> Entry<'a> {
    let name = match parent {
        Some(_) => Path::new(path.file_name().unwrap_or_default()),
        None => path,
    };
    Entry { parent, name }
}
fn id(status: &Status) -> (u64, u64) {
    (status.st_dev, status.st_ino)
}
fn failure(path: &Path, e: &io::Error) -> String {
    format!("cannot remove {}: {}", quote(path), bu_diag::file_error(e))
}
impl Remover<'_> {
    fn report(&mut self, message: String) {
        self.diag.error(message, 1);
        self.failed = true;
    }

    /// Depth first, with names in byte order. Only the deepest directory is
    /// open. Its parent is reached through dot-dot and must be the directory
    /// that was read before, or the rest of the operand is left alone.
    fn operand(&mut self, operand: &Path) {
        let mut ancestors = std::collections::HashSet::new();
        let mut levels: Vec<Level> = Vec::new();
        let mut open = None;
        let mut path = operand.to_owned();
        loop {
            let visit = self.visit(entry(open.as_ref(), &path), &path, &levels, &ancestors);
            let mut kept = match visit {
                Ok(Visit::Removed) => false,
                Ok(Visit::Kept) => true,
                Ok(Visit::Descend(dir, level)) => {
                    open = Some(dir);
                    ancestors.insert(id(&level.status));
                    levels.push(*level);
                    false
                }
                Err(message) => {
                    self.report(message);
                    true
                }
            };
            loop {
                let Some(level) = levels.last_mut() else {
                    return;
                };
                if path.as_os_str().len() > level.path_len {
                    path.pop();
                }
                level.kept |= kept;
                if let Some(name) = level.names.next() {
                    path.push(name);
                    break;
                }
                let Some(done) = levels.pop() else { return };
                ancestors.remove(&id(&done.status));
                if let Some(parent) = levels.last() {
                    let up = Entry {
                        parent: open.as_ref(),
                        name: Path::new(".."),
                    };
                    let reached = up.open_directory().and_then(|dir| {
                        bu_walk::verify_directory(&dir, id(&parent.status)).map(|()| dir)
                    });
                    match reached {
                        Ok(dir) => open = Some(dir),
                        Err(e) => return self.report(failure(&path, &e)),
                    }
                } else {
                    open = None;
                }
                kept = done.kept
                    || match self.remove(entry(open.as_ref(), &path), &path, &done.status) {
                        Ok(removed) => !removed,
                        Err(message) => {
                            self.report(message);
                            true
                        }
                    };
            }
        }
    }

    fn visit(
        &mut self,
        at: Entry,
        path: &Path,
        levels: &[Level],
        ancestors: &std::collections::HashSet<(u64, u64)>,
    ) -> Result<Visit, String> {
        let error = |e: io::Error| failure(path, &e);
        let status = match at.status() {
            Ok(status) => status,
            Err(e) if self.ask == "force" && e.kind() == io::ErrorKind::NotFound => {
                return Ok(Visit::Removed)
            }
            Err(e) => return Err(error(e)),
        };
        if Some(id(&status)) == self.root {
            let q = quote(path);
            let hint = "use --no-preserve-root to override this failsafe";
            return Err(format!(
                "it is dangerous to operate recursively on {q}\nrm: {hint}"
            ));
        }
        if self.one_file_system
            && levels
                .first()
                .is_some_and(|top| top.status.st_dev != status.st_dev)
        {
            let q = quote(path);
            return Err(format!("skipping {q}, since it's on a different device"));
        }
        let mut contents = None;
        if status.is_dir() {
            if ancestors.contains(&id(&status)) {
                let q = quote(path);
                return Err(format!("cannot remove {q}: directory cycle"));
            }
            if !self.recursive && !self.dir {
                let q = quote(path);
                return Err(format!("cannot remove {q}: Is a directory"));
            }
            if self.recursive {
                let dir = match at.open_directory() {
                    Ok(dir) => dir,
                    Err(e)
                        if e.kind() == io::ErrorKind::PermissionDenied && self.ask == "force" =>
                    {
                        // rmdir itself checks emptiness without reading children.
                        return self
                            .remove(at, path, &status)
                            .map(|_| Visit::Removed)
                            .map_err(|_| error(e));
                    }
                    Err(e) => return Err(error(e)),
                };
                bu_walk::verify_directory(&dir, id(&status)).map_err(error)?;
                let names = directory_names(&dir).map_err(error)?;
                contents = (!names.is_empty()).then_some((dir, names));
            }
        }
        let Some((dir, mut names)) = contents else {
            let removed = self.remove(at, path, &status)?;
            return Ok(if removed { Visit::Removed } else { Visit::Kept });
        };
        if self.ask == "always" && !confirm(format!("descend into directory {}", quote(path))) {
            return Ok(Visit::Kept);
        }
        names.sort_unstable();
        // Without search permission neither the entries nor dot-dot can be reached.
        let here = Entry {
            parent: Some(&dir),
            name: Path::new("."),
        };
        if let Err(e) = here.status() {
            for name in names {
                self.report(failure(&path.join(name), &e));
            }
            return Ok(Visit::Kept);
        }
        let level = Level {
            path_len: path.as_os_str().len(),
            status,
            names: names.into_iter(),
            kept: false,
        };
        Ok(Visit::Descend(dir, Box::new(level)))
    }

    /// Returns false if the user declined.
    fn remove(&mut self, at: Entry, path: &Path, status: &Status) -> Result<bool, String> {
        let directory = status.is_dir();
        if self.ask == "always" || self.guard {
            let protected = !status.is_symlink() && !at.is_writable();
            if self.ask == "always" || protected {
                let kind = if directory {
                    "directory"
                } else if status.is_symlink() {
                    "symbolic link"
                } else if status.st_mode & 0o170000 == bu_sys::S_IFIFO {
                    "fifo"
                } else if status.st_size == 0 {
                    "regular empty file"
                } else {
                    "regular file"
                };
                let prefix = if protected { "write-protected " } else { "" };
                if !confirm(format!("remove {prefix}{kind} {}", quote(path))) {
                    return Ok(false);
                }
            }
        }
        match at.remove(directory) {
            Err(e) if self.ask == "force" && e.kind() == io::ErrorKind::NotFound => {
                return Ok(true)
            }
            result => result.map_err(|e| failure(path, &e))?,
        }
        if self.verbose {
            let q = quote(path);
            let kind = if directory { "directory " } else { "" };
            self.reports.line(format_args!("removed {kind}{q}"))
        }
        Ok(true)
    }
}
