use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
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
    Spec::new("always", Some('i'), Arg::Flag),
    Spec::new("once", Some('I'), Arg::Flag),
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
fn main() -> ExitCode {
    let name = "rm";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    let mut opts = Options {
        preserve_root: true,
        ..Options::default()
    };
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
                ask = match o.value.map(|v| v.to_string_lossy()).as_deref() {
                    None | Some("always" | "yes") => "always",
                    Some("once") => "once",
                    Some("never" | "no" | "none") => "never",
                    Some(s) => {
                        return diag.usage(format!("invalid argument ‘{s}’ for ‘--interactive’"), 1)
                    }
                }
            }
            "recursive" | "" => recursive = true,
            "dir" => dir = true,
            "verbose" => verbose = true,
            "one-file-system" => opts.one_file_system = true,
            "preserve-root" => {
                opts.preserve_root = true;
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
                opts.preserve_root = false;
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
        if end < bytes.len() && !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            status = diag.error(
                format!("cannot remove {}: Not a directory", quote(Path::new(arg))),
                1,
            );
            continue;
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
        let tree = Tree {
            descend: recursive,
            skip: Cell::new(false),
        };
        let mut kept = HashSet::new();

        walk(&tree, path, opts, |p, event| {
            let q = quote(p);
            let error = |e: &io::Error| format!("cannot remove {q}: {}", bu_diag::file_error(e));
            let entering = matches!(event, Ok(Event::Enter) | Err(_));
            let result = (|| -> Result<bool, String> {
                let directory = match event {
                    Ok(Event::Protected) => {
                        let hint = "use --no-preserve-root to override this failsafe";
                        return Err(format!(
                            "it is dangerous to operate recursively on {q}\nrm: {hint}"
                        ));
                    }
                    Ok(Event::Boundary) => {
                        return Err(format!("skipping {q}, since it's on a different device"))
                    }
                    Ok(Event::Cycle) => return Err(format!("cannot remove {q}: directory cycle")),
                    Err(e) if force && e.kind() == io::ErrorKind::NotFound => return Ok(true),
                    Err(e) => return Err(error(&e)),
                    Ok(Event::Enter) => {
                        if !recursive && !dir {
                            return Err(format!("cannot remove {q}: Is a directory"));
                        }
                        if recursive
                            && ask == "always"
                            && !fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
                            && !confirm(format!("descend into directory {q}"))
                        {
                            tree.skip.set(true);
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                    Ok(Event::Leave) => {
                        if kept.remove(p) {
                            return Ok(false);
                        }
                        true
                    }
                    Ok(Event::Leaf(_)) => false,
                };
                let meta = p.symlink_metadata().map_err(|e| error(&e))?;
                let protected = !meta.is_symlink()
                    && bu_sys::access(p.as_os_str().as_bytes(), bu_sys::W_OK).is_err();
                if ask == "always"
                    || (protected && matches!(ask, "default" | "once") && bu_sys::isatty_fd(0))
                {
                    let kind = if directory {
                        "directory"
                    } else if meta.is_symlink() {
                        "symbolic link"
                    } else if meta.len() == 0 {
                        "regular empty file"
                    } else {
                        "regular file"
                    };
                    let prefix = if protected { "write-protected " } else { "" };
                    if !confirm(format!("remove {prefix}{kind} {q}")) {
                        return Ok(false);
                    }
                }
                let removed = if directory {
                    fs::remove_dir(p)
                } else {
                    fs::remove_file(p)
                };
                if let Err(e) = removed {
                    if force && e.kind() == io::ErrorKind::NotFound {
                        return Ok(true);
                    }
                    return Err(error(&e));
                }
                if verbose {
                    let kind = if directory { "directory " } else { "" };
                    println!("removed {kind}{q}")
                }
                Ok(true)
            })();
            if result != Ok(true) {
                if let Some(parent) = p.parent() {
                    kept.insert(parent.to_owned());
                }
                if entering {
                    kept.insert(p.to_owned());
                }
                if let Err(e) = result {
                    status = diag.error(e, 1)
                }
            }
        });
    }
    status
}
use bu_walk::{walk, Disk, Event, FileSystem, Node, Options};
use std::{
    cell::Cell,
    collections::HashSet,
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
fn quote(p: &Path) -> String {
    bu_quote::Style::ShellAlways.quote(&p.to_string_lossy())
}
fn confirm(question: String) -> bool {
    let mut answer = String::new();
    write!(io::stderr().lock(), "rm: {question}? ").is_ok()
        && io::stdin().read_line(&mut answer).is_ok()
        && answer.starts_with(['y', 'Y'])
}
// The walker calls children immediately after Enter. A declined descent
// must not even enumerate the subtree.
struct Tree {
    descend: bool,
    skip: Cell<bool>,
}
impl FileSystem for Tree {
    fn stat(&self, p: &Path, follow: bool) -> io::Result<Node> {
        Disk.stat(p, follow)
    }
    fn children(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        if !self.descend || self.skip.replace(false) {
            return Ok(Vec::new());
        }
        if !p.symlink_metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Disk.children(p)
    }
}
