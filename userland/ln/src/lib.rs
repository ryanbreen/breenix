#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::BufRead;
use std::process::ExitCode;
const HELP: &str = "Usage: ln [OPTION]... TARGET... [DESTINATION]
Make hard links, or symbolic links with -s.
  -s --symbolic   -r --relative  Store a relative symbolic target
  -f --force  Replace existing entries   -i --interactive  Ask first
  -n --no-dereference  Treat a destination symlink as a file
  -T --no-target-directory  Require a single link name
  -t --target-directory=DIR  Put links in DIR
  -L --logical  Link the referent   -P --physical  Link the symlink
  -d -F --directory  Request a directory hard link
  -b --backup[=CONTROL]  Keep old entries   -S --suffix=TEXT  Set backup suffix
  -v --verbose  Report new links
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("symbolic", Some('s'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("interactive", Some('i'), Arg::Flag),
    Spec::new("relative", Some('r'), Arg::Flag),
    Spec::new("no-dereference", Some('n'), Arg::Flag),
    Spec::new("no-target-directory", Some('T'), Arg::Flag),
    Spec::new("target-directory", Some('t'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("logical", Some('L'), Arg::Flag),
    Spec::new("physical", Some('P'), Arg::Flag),
    Spec::new("directory", Some('d'), Arg::Flag),
    Spec::new("", Some('F'), Arg::Flag),
    Spec::new("backup", None, Arg::Optional),
    Spec::short_only("short-backup", 'b'),
    Spec::new("suffix", Some('S'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "ln";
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

    let mut symbolic = false;
    let mut logical = false;
    let mut relative = false;
    let mut literal = false;
    let mut nofollow = false;
    let mut target = None;
    let mut verbose = false;
    let mut overwrite = "";
    let mut backup = false;
    let mut method = None;
    let mut suffix = None;
    let mut directory = false;
    for o in parsed.options {
        match o.name {
            "symbolic" => symbolic = true,
            "relative" => relative = true,
            "no-target-directory" => literal = true,
            "no-dereference" => nofollow = true,
            "target-directory" => {
                if target.is_some() {
                    return diag.usage("multiple target directories specified", 1);
                }
                target = o.value.map(Path::new)
            }
            "force" | "interactive" => overwrite = o.name,
            "verbose" => verbose = true,
            "physical" => logical = false,
            "logical" => logical = true,
            "backup" | "short-backup" => {
                backup = true;
                method = o.value
            }
            "suffix" => {
                backup = true;
                suffix = o.value
            }
            "directory" | "" => directory = true,
            _ => {}
        }
    }
    if files.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    if relative && !symbolic {
        return diag.usage("cannot do --relative without --symbolic", 1);
    }
    if literal && target.is_some() {
        return diag.usage(
            "cannot combine --target-directory and --no-target-directory",
            1,
        );
    }
    let mut files = files;
    let mut dest = None;
    if let Some(dir) = target {
        if !dir.is_dir() {
            return diag.error(format!("target {} is not a directory", q(dir)), 1);
        }
    } else if files.len() == 1 && !literal {
        target = Some(Path::new("."))
    } else {
        if files.len() < 2 {
            return diag.usage(
                format!(
                    "missing destination file operand after {}",
                    q(Path::new(files[0]))
                ),
                1,
            );
        }
        let last = Path::new(files.pop().unwrap());
        if !(literal || nofollow && last.is_symlink()) && last.is_dir() {
            target = Some(last)
        } else if files.len() > 1 {
            return diag.usage(format!("target {} is not a directory", q(last)), 1);
        } else {
            dest = Some(last)
        }
    }
    let backups = if backup {
        match Backup::from_env(method, suffix) {
            Ok(v) => v,
            Err(e) => return diag.usage(e, 1),
        }
    } else {
        Backup::None
    };
    let mut reports = bu_diag::Reports::default();
    let mut status = ExitCode::SUCCESS;
    for arg in files {
        let src = Path::new(arg);
        let dst = if let Some(dir) = target {
            dir.join(src.file_name().unwrap_or(src.as_os_str()))
        } else {
            dest.unwrap().to_owned()
        };
        let parent = parent_dir(&dst);
        let mut source = src.to_owned();
        let mut saved = None;
        let mut same = false;
        let result = (|| -> io::Result<bool> {
            if relative {
                source = realpath::relative(&realpath::missing(parent)?, &realpath::missing(src)?)
            } else if !symbolic && logical {
                source = fs::canonicalize(src)?
            }
            if !symbolic && !directory && source.symlink_metadata()?.is_dir() {
                return Err(io::Error::from_raw_os_error(1));
            }
            let create = |to: &Path| {
                if symbolic {
                    std::os::unix::fs::symlink(&source, to)
                } else {
                    fs::hard_link(&source, to)
                }
            };
            match create(&dst) {
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && (!overwrite.is_empty() || !matches!(backups, Backup::None)) => {}
                other => return other.map(|_| true),
            }
            let old = dst.symlink_metadata()?;
            if old.is_dir() {
                return Err(io::Error::from_raw_os_error(21));
            }
            // Replacing the only name of the file a symbolic link leads to loses it.
            let last_name = symbolic
                && old.nlink() == 1
                && src
                    .metadata()
                    .is_ok_and(|m| (m.dev(), m.ino()) == (old.dev(), old.ino()));
            if (last_name || same_entry(src, &dst))
                && (!symbolic || matches!(backups, Backup::None))
            {
                same = true;
                return Ok(false);
            }
            if overwrite == "interactive" {
                eprint!("ln: replace {}? ", q(&dst));
                let mut line = Vec::new();
                io::stdin().lock().read_until(b'\n', &mut line)?;
                if !matches!(line.first(), Some(b'y' | b'Y')) {
                    status = ExitCode::FAILURE;
                    return Ok(false);
                }
            }
            // Stage in the same directory. A failed link keeps the old name.
            let temp = parent.join(format!(".ln-{}", std::process::id()));
            create(&temp)?;
            let change = (|| -> io::Result<()> {
                if let Some(path) = backups.name(&dst)? {
                    if same_entry(&path, src)
                        || same_entry(&path, &dst)
                        || path
                            .symlink_metadata()
                            .is_ok_and(|m| (m.dev(), m.ino()) == (old.dev(), old.ino()))
                    {
                        return Err(io::Error::from_raw_os_error(17));
                    }
                    fs::rename(&dst, &path)?;
                    saved = Some(path)
                }
                if let Err(e) = fs::rename(&temp, &dst) {
                    if let Some(path) = &saved {
                        fs::rename(path, &dst)?
                    }
                    return Err(e);
                }
                Ok(())
            })();
            // A rename between two links to one inode succeeds but keeps both names.
            let _ = fs::remove_file(temp);
            change.map(|_| true)
        })();
        if same {
            status = diag.error(format!("{} and {} are the same file", q(src), q(&dst)), 1)
        }
        match result {
            Ok(true) if verbose => {
                let arrow = if symbolic { "->" } else { "=>" };
                let prefix = saved.map(|p| format!("{} ~ ", q(&p))).unwrap_or_default();
                reports.line(format_args!("{prefix}{} {arrow} {}", q(&dst), q(&source)))
            }
            Err(e) => {
                if !symbolic
                    && e.kind() == io::ErrorKind::NotFound
                    && source.symlink_metadata().is_err()
                {
                    status = diag.error(
                        format!("failed to access {}: {}", q(src), bu_diag::file_error(&e)),
                        1,
                    );
                    continue;
                }
                if !symbolic && !directory && source.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    let label = String::from_utf8(
                        bu_quote::Style::ShellEscape
                            .quote_bytes(src.as_os_str().as_encoded_bytes()),
                    )
                    .expect("shell escape quotes malformed bytes");
                    status = diag.error(format!("{label}: hard link not allowed for directory"), 1);
                    continue;
                }
                let kind = if symbolic { "symbolic" } else { "hard" };
                let detail = if symbolic || e.kind() == io::ErrorKind::AlreadyExists {
                    String::new()
                } else {
                    format!(" => {}", q(src))
                };
                status = diag.error(
                    format!(
                        "failed to create {kind} link {}{detail}: {}",
                        q(&dst),
                        bu_diag::file_error(&e)
                    ),
                    1,
                )
            }
            _ => {}
        }
    }
    reports.finish(&diag, status)
}
use bu_copy::Backup;
use std::{fs, io, os::unix::fs::MetadataExt, path::Path};
fn q(p: &Path) -> String {
    bu_quote::diagnostic(p)
}
fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
/// Whether two spellings name one directory entry. Other links to the same
/// inode are separate entries, which can be replaced without losing the file.
fn same_entry(a: &Path, b: &Path) -> bool {
    let parent = |p| parent_dir(p).metadata().map(|m| (m.dev(), m.ino()));
    a.file_name().is_some()
        && a.file_name() == b.file_name()
        && matches!((parent(a), parent(b)), (Ok(a), Ok(b)) if a == b)
}
