#![forbid(unsafe_code)]
use bu_copy::{
    Backup, Engine, Follow, Operation, Options, Overwrite, OwnershipError, Preserve, Sparse,
};
use bu_diag::{file_error, Diagnostics};
use bu_opt::{Arg, Spec};
use std::io::BufRead;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{self as unix, DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

const COMMON: [Spec; 10] = [
    Spec::new("backup", None, Arg::Optional),
    Spec::short_only("b", 'b'),
    Spec::new("suffix", Some('S'), Arg::Required),
    Spec::new("target-directory", Some('t'), Arg::Required),
    Spec::new("no-target-directory", Some('T'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("context", None, Arg::Optional),
    Spec::short_only("Z", 'Z'),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const REPLACE: [Spec; 6] = [
    Spec::new("interactive", Some('i'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("no-clobber", Some('n'), Arg::Flag),
    Spec::new("update", None, Arg::Optional),
    Spec::short_only("u", 'u'),
    Spec::new("strip-trailing-slashes", None, Arg::Flag),
];
const COPY: [Spec; 19] = [
    Spec::new("attributes-only", None, Arg::Flag),
    Spec::new("copy-contents", None, Arg::Flag),
    Spec::new("link", Some('l'), Arg::Flag),
    Spec::new("symbolic-link", Some('s'), Arg::Flag),
    Spec::new("archive", Some('a'), Arg::Flag),
    Spec::new("recursive", Some('R'), Arg::Flag),
    Spec::short_only("r", 'r'),
    Spec::new("parents", None, Arg::Flag),
    Spec::new("preserve", None, Arg::Optional),
    Spec::short_only("p", 'p'),
    Spec::new("no-preserve", None, Arg::Required),
    Spec::new("no-dereference", Some('P'), Arg::Flag),
    Spec::new("dereference", Some('L'), Arg::Flag),
    Spec::short_only("H", 'H'),
    Spec::short_only("d", 'd'),
    Spec::new("sparse", None, Arg::Required),
    Spec::new("reflink", None, Arg::Optional),
    Spec::new("remove-destination", None, Arg::Flag),
    Spec::new("one-file-system", Some('x'), Arg::Flag),
];
const INSTALL: [Spec; 9] = [
    Spec::short_only("c", 'c'),
    Spec::new("preserve-context", None, Arg::Flag),
    Spec::new("directory", Some('d'), Arg::Flag),
    Spec::new("mode", Some('m'), Arg::Required),
    Spec::new("owner", Some('o'), Arg::Required),
    Spec::new("group", Some('g'), Arg::Required),
    Spec::short_only("D", 'D'),
    Spec::new("compare", Some('C'), Arg::Flag),
    Spec::new("preserve-timestamps", Some('p'), Arg::Flag),
];
fn quote(p: &Path) -> String {
    bu_quote::diagnostic(p)
}
thread_local! {
    static REPORTS:std::cell::RefCell<bu_diag::Reports>=Default::default();
}
fn report(src: &Path, dst: &Path, backup: Option<&Path>, action: bu_copy::Action) {
    let suffix = backup
        .map(|p| format!(" (backup: {})", quote(p)))
        .unwrap_or_default();
    REPORTS.with_borrow_mut(|reports| {
        let prefix = match action {
            bu_copy::Action::Rename => "renamed ",
            bu_copy::Action::Copy => "",
            bu_copy::Action::Parent => {
                return reports.bytes(&[
                    src.as_os_str().as_encoded_bytes(),
                    b" -> ",
                    dst.as_os_str().as_encoded_bytes(),
                    b"\n",
                ])
            }
            bu_copy::Action::CrossDevice => "copied ",
        };
        reports.line(format_args!(
            "{prefix}{} -> {}{suffix}",
            quote(src),
            quote(dst)
        ));
        if action == bu_copy::Action::CrossDevice {
            reports.line(format_args!("removed {}", quote(src)))
        }
    })
}
fn preserve(p: &mut Preserve, list: &str, enable: bool) -> Result<(), String> {
    for part in list.split(',') {
        match part {
            "mode" => p.mode = enable,
            "ownership" => p.ownership = enable,
            "timestamps" => p.timestamps = enable,
            "links" => p.links = enable,
            "all" => {
                *p = if enable {
                    Preserve::ALL
                } else {
                    Preserve::default()
                }
            }
            "xattr" | "context" if !enable => (),
            _ => return Err(format!("invalid argument '{part}' for '--preserve'")),
        }
    }
    Ok(())
}

#[derive(Default)]
struct Install {
    directory: bool,
    leading: bool,
    mode: Option<u32>,
    owner: Option<u32>,
    group: Option<u32>,
}
impl Install {
    fn bits(&self) -> u32 {
        self.mode.unwrap_or(0o755)
    }
    fn mkdir(&self, path: &Path, verbose: bool) -> io::Result<()> {
        if path.as_os_str().is_empty() {
            return Ok(());
        }
        let mut missing = Vec::new();
        for p in path.ancestors() {
            if p.as_os_str().is_empty() || p.is_dir() {
                break;
            }
            missing.push(p);
        }
        for p in missing.into_iter().rev() {
            fs::DirBuilder::new().mode(0o700).create(p)?;
            if verbose {
                REPORTS.with_borrow_mut(|reports| {
                    reports.line(format_args!("install: creating directory {}", quote(p)))
                })
            }
            if p != path || !self.directory {
                fs::set_permissions(p, fs::Permissions::from_mode(0o755))?
            }
        }
        if self.directory {
            if self.owner.is_some() || self.group.is_some() {
                unix::chown(path, self.owner, self.group)
                    .map_err(|e| io::Error::new(e.kind(), OwnershipError(e)))?
            }
            fs::set_permissions(path, fs::Permissions::from_mode(self.bits()))?;
        }
        Ok(())
    }
}

/// Breenix keeps its first wording for a refused owner or group.
const NAMES_OWNERSHIP: bool = cfg!(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd"
));

fn ownership(e: &io::Error) -> Option<&io::Error> {
    e.get_ref()?.downcast_ref::<OwnershipError>().map(|e| &e.0)
}

fn help(name: &str) -> String {
    let extra = match name {
        "cp" => {
            "  -a, --archive  Copy trees with links and attributes intact
  -r, -R, --recursive  Descend into directories
  -l, --link  Create hard links
  -s, --symbolic-link  Create symbolic links
  --attributes-only  Leave existing file contents intact
  --copy-contents  Read special files when copying trees
  -H -L -P  Follow argument links, all links or no links
  -d  Keep symbolic and hard links
  -p, --preserve[=LIST]  Keep mode, ownership and timestamps by default
  --no-preserve=LIST  Exclude named attributes
  --parents  Append source paths to the target directory
  --sparse=WHEN  Seek over zeros (always, auto, never)
  --reflink[=WHEN]  Use auto for ordinary copies without cloning
  --remove-destination  Unlink the old output before creating a file
  -x, --one-file-system  Stay on the source filesystem\n"
        }
        "install" => {
            "  -d, --directory  Create directories instead of copying
  -D  Create missing leading directories
  -c  Use the default copy behavior
  --preserve-context  Request source labels (unavailable)
  -m, --mode=MODE  Set permissions (default 755)
  -o, --owner=USER  Set owner
  -g, --group=GROUP  Set group
  -C, --compare  Leave equivalent files alone
  -p, --preserve-timestamps  Keep source times\n"
        }
        _ => "  --no-copy  Require a rename\n",
    };
    let replace = if name == "install" {
        ""
    } else {
        "  -i, --interactive  Ask before replacement
  -f, --force  Force replacement
  -n, --no-clobber  Keep existing files
  -u, --update[=WHEN]  Replace only older files by default
  --strip-trailing-slashes  Trim source names\n"
    };
    format!(
        "Usage: {name} [OPTION]... SOURCE... DEST
{name} files at DEST or use -t DIRECTORY before sources.
{extra}{replace}  -b, --backup[=CONTROL]  Save replaced files
  -S, --suffix=TEXT  Select the simple backup suffix
  -t, --target-directory=DIR  Put all outputs in DIR
  -T, --no-target-directory  Use DEST literally
  -v, --verbose  Report completed operations
  -Z, --context[=LABEL]  Request security labeling (unavailable)
  --help  Show usage
  --version  Show release\n"
    )
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("cp", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let status = execute(name, version, argv);
    REPORTS.take().finish(&Diagnostics(name), status)
}
fn execute(name: &str, version: &str, argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    let moving = name == "mv";
    let installing = name == "install";
    let mut opts = match name {
        "mv" => Options::moving(),
        "install" => Options::install(),
        _ => Options::default(),
    };
    let mut table = Vec::from(COMMON);
    if !installing {
        table.extend(REPLACE)
    }
    if moving {
        table.push(Spec::new("no-copy", None, Arg::Flag))
    } else if installing {
        table.extend(INSTALL)
    } else {
        table.extend(COPY)
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(&table, &args) {
        Ok(p) => p,
        Err(e) => return d.usage_os(&e, 1),
    };
    let mut install = Install::default();
    let (mut verbose, mut parents, mut literal, mut backup, mut strip, mut fail_skip) =
        (false, false, false, false, false, false);
    let (mut control, mut suffix, mut target, mut follow) = (None, None, None, None);
    for o in parsed.options {
        let val = match o.name {
            "owner" | "group" | "backup" | "suffix" | "target-directory" | "context" => None,
            _ => match o.value {
                None => None,
                Some(v) => match v.to_str() {
                    Some(s) => Some(s),
                    None => {
                        return d.error(
                            format!(
                                "invalid argument {} for '--{}'",
                                bu_quote::locale(v),
                                o.name
                            ),
                            1,
                        )
                    }
                },
            },
        };
        let s = val.unwrap_or("");
        match o.name {
            "help" => return d.help(&help(name), 0),
            "version" => return d.version(version, 0),
            "archive" => {
                opts.recursive = true;
                follow = Some(Follow::Physical);
                opts.preserve = Preserve::ALL
            }
            "recursive" | "r" => opts.recursive = true,
            "no-dereference" => follow = Some(Follow::Physical),
            "dereference" => follow = Some(Follow::Logical),
            "H" => follow = Some(Follow::Arguments),
            "d" => {
                follow = Some(Follow::Physical);
                opts.preserve.links = true
            }
            "p" | "preserve" | "no-preserve" => {
                if let Err(e) = preserve(
                    &mut opts.preserve,
                    val.unwrap_or("mode,ownership,timestamps"),
                    o.name != "no-preserve",
                ) {
                    return d.error(e, 1);
                }
            }
            "parents" => parents = true,
            "c" => (),
            "preserve-context" => {
                d.error(
                    "WARNING: ignoring --preserve-context; this kernel is not SELinux-enabled",
                    0,
                );
            }
            "copy-contents" => opts.copy_contents = true,
            "link" | "symbolic-link" | "attributes-only" => {
                let op = match o.name {
                    "link" => Operation::HardLink,
                    "symbolic-link" => Operation::SymbolicLink,
                    _ => Operation::AttributesOnly,
                };
                if opts.operation != Operation::Copy && opts.operation != op {
                    return d.error("cannot make both hard and symbolic links", 1);
                }
                opts.operation = op;
            }
            "strip-trailing-slashes" => strip = true,
            "sparse" => {
                opts.sparse = match s {
                    "always" => Sparse::Always,
                    "never" => Sparse::Never,
                    "auto" => Sparse::Auto,
                    _ => return d.error(format!("invalid argument '{s}' for '--sparse'"), 1),
                }
            }
            "reflink" => match val.unwrap_or("always") {
                "auto" | "never" => (),
                "always" => return d.error("failed to clone: Operation not supported", 1),
                _ => return d.error(format!("invalid argument '{s}' for '--reflink'"), 1),
            },
            "force" => {
                opts.force = true;
                if moving {
                    opts.overwrite = Overwrite::Replace
                }
            }
            "interactive" => opts.overwrite = Overwrite::Interactive,
            "no-clobber" => opts.overwrite = Overwrite::NoClobber,
            "u" | "update" => match val.unwrap_or("older") {
                "older" => opts.update = true,
                "all" => opts.update = false,
                "none" | "none-fail" => {
                    opts.overwrite = Overwrite::NoClobber;
                    fail_skip = s == "none-fail"
                }
                _ => return d.error(format!("invalid argument '{s}' for '--update'"), 1),
            },
            "verbose" => verbose = true,
            "no-target-directory" => literal = true,
            "target-directory" => {
                if target.replace(Path::new(o.value.unwrap())).is_some() {
                    return d.error("multiple target directories specified", 1);
                }
            }
            "backup" | "b" => {
                backup = true;
                control = o.value
            }
            "suffix" => {
                backup = true;
                suffix = o.value
            }
            "remove-destination" => opts.remove_destination = true,
            "one-file-system" => opts.one_file_system = true,
            "no-copy" => opts.rename_only = true,
            "mode" => match chown::mode(s, 0, false, 0) {
                Some(n) => install.mode = Some(n),
                None => return d.error(format!("invalid mode '{s}'"), 1),
            },
            "owner" => match chown::user(o.value.unwrap()) {
                Some((n, _)) => install.owner = Some(n),
                None => {
                    return d.error(
                        format!("invalid user {}", bu_quote::diagnostic(o.value.unwrap())),
                        1,
                    )
                }
            },
            "group" => match chown::group(o.value.unwrap()) {
                Some(n) => install.group = Some(n),
                None => {
                    return d.error(
                        format!("invalid group {}", bu_quote::diagnostic(o.value.unwrap())),
                        1,
                    )
                }
            },
            "directory" => install.directory = true,
            "D" => install.leading = true,
            "compare" => opts.compare = true,
            "preserve-timestamps" => opts.preserve.timestamps = true,
            "Z" | "context" => {
                if o.value.is_some() {
                    d.error(
                        "warning: ignoring --context; it requires an SELinux/SMACK-enabled kernel",
                        0,
                    );
                }
            }
            _ => unreachable!(),
        }
    }
    let mut files = parsed.operands;
    if files.is_empty() {
        return d.usage("missing file operand", 1);
    }
    if install.directory {
        if target.is_some() || literal {
            return d.error(
                "target directory not allowed when installing a directory",
                1,
            );
        }
        let mut status = ExitCode::SUCCESS;
        for f in files {
            if let Err(e) = install.mkdir(Path::new(f), verbose) {
                let refused = ownership(&e);
                let what = if NAMES_OWNERSHIP && refused.is_some() {
                    "change owner and permissions of"
                } else {
                    "create directory"
                };
                let reason = file_error(refused.unwrap_or(&e));
                status = d.error(
                    format!("cannot {what} {}: {reason}", quote(Path::new(f))),
                    1,
                )
            }
        }
        return status;
    }
    if installing {
        if opts.compare && opts.preserve.timestamps {
            return d.error(
                "options --compare (-C) and --preserve-timestamps are mutually exclusive",
                1,
            );
        }
        opts.operation = Operation::Install {
            mode: install.bits(),
            owner: install.owner,
            group: install.group,
        };
    }
    if backup {
        if opts.overwrite == Overwrite::NoClobber {
            return d.error(
                "options --backup and --no-clobber are mutually exclusive",
                1,
            );
        }
        opts.backup = match Backup::from_env(control, suffix) {
            Ok(b) => b,
            Err(e) => return d.usage(e, 1),
        };
    }
    if verbose {
        opts.report = Some(report)
    }
    opts.follow = follow.unwrap_or(if opts.recursive {
        Follow::Physical
    } else {
        Follow::Logical
    });
    if target.is_some() && literal {
        return d.error(
            "cannot combine --target-directory and --no-target-directory",
            1,
        );
    }
    let dest = target.unwrap_or_else(|| Path::new(files.pop().unwrap()));
    if files.is_empty() {
        return d.usage(
            format!("missing destination file operand after {}", quote(dest)),
            1,
        );
    }
    if target.is_some() && install.leading {
        if let Err(e) = install.mkdir(dest, verbose) {
            return d.error(file_error(&e), 1);
        }
    }
    let directory = !literal && dest.is_dir();
    if !directory && (target.is_some() || files.len() > 1 || parents) {
        return d.error(format!("target {} is not a directory", quote(dest)), 1);
    }
    opts.parents = parents;
    let default_move = moving && opts.overwrite == Overwrite::Replace;
    let operation = opts.operation;
    let mut engine = Engine::new(opts);
    let mut status = ExitCode::SUCCESS;
    for f in files {
        let stripped: PathBuf;
        let src = if strip {
            stripped = Path::new(f).iter().collect();
            stripped.as_path()
        } else {
            Path::new(f)
        };
        let dst = if !directory {
            dest.to_owned()
        } else if parents {
            dest.join(src.strip_prefix("/").unwrap_or(src))
        } else if name == "cp"
            && f.as_encoded_bytes()
                .rsplit(|&b| b == b'/')
                .find(|s| !s.is_empty())
                == Some(b".")
        {
            // Path::file_name normalizes away a final dot.
            dest.to_owned()
        } else {
            dest.join(src.file_name().unwrap_or(std::ffi::OsStr::new(".")))
        };
        if let Some(parent) = dst
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && install.leading)
        {
            if let Err(e) = install.mkdir(parent, verbose) {
                status = d.error(
                    format!(
                        "cannot create directory {}: {}",
                        quote(parent),
                        file_error(&e)
                    ),
                    1,
                );
                continue;
            }
        }
        let mut declined = false;
        let result = engine.run(src, &dst, |path| {
            if default_move {
                let mode = fs::symlink_metadata(path)?.permissions().mode() & 0o7777;
                let bits = bu_sys::mode_string(mode);
                eprint!(
                    "mv: replace {}, overriding mode {mode:04o} ({})? ",
                    quote(path),
                    &bits[1..]
                );
            } else {
                eprint!("{name}: overwrite {}? ", quote(path));
            }
            io::stderr().flush()?;
            let mut answer = Vec::new();
            io::stdin().lock().read_until(b'\n', &mut answer)?;
            let yes = matches!(answer.first(), Some(b'y' | b'Y'));
            declined |= !yes;
            Ok(yes)
        });
        match result {
            Ok(_) if declined => status = ExitCode::FAILURE,
            Ok(bu_copy::Outcome::Skipped) if fail_skip => {
                status = d.error(format!("not replacing {}", quote(&dst)), 1)
            }
            Ok(_) => (),
            Err(e) => {
                let reason = file_error(ownership(&e).unwrap_or(&e));
                let msg = match reason.as_str() {
                    _ if NAMES_OWNERSHIP && ownership(&e).is_some() => {
                        format!("cannot change ownership of {}: {reason}", quote(&dst))
                    }
                    "source and destination are the same file" | "same directory" => {
                        format!("{} and {} are the same file", quote(src), quote(&dst))
                    }
                    _ if !moving
                        && dst.as_os_str().as_encoded_bytes().ends_with(b"/")
                        && src.is_file()
                        && !dst.exists() =>
                    {
                        format!(
                            "cannot create regular file {}: No such file or directory",
                            quote(&dst)
                        )
                    }
                    _ if e.kind() == io::ErrorKind::AlreadyExists
                        && e.get_ref().is_none()
                        && matches!(operation, Operation::HardLink | Operation::SymbolicLink) =>
                    {
                        let kind = if operation == Operation::HardLink {
                            "hard"
                        } else {
                            "symbolic"
                        };
                        format!(
                            "cannot create {kind} link {} to {}: File exists",
                            quote(&dst),
                            quote(src)
                        )
                    }
                    _ if e.kind() == io::ErrorKind::IsADirectory
                        && e.get_ref().is_none()
                        && src.is_dir() =>
                    {
                        let prefix = if installing { "" } else { "-r not specified; " };
                        format!("{prefix}omitting directory {}", quote(src))
                    }
                    _ if e.kind() == io::ErrorKind::NotFound
                        && fs::symlink_metadata(src).is_err() =>
                    {
                        format!("cannot stat {}: {reason}", quote(src))
                    }
                    _ if e.raw_os_error().is_some() || ownership(&e).is_some() => format!(
                        "cannot {} {} to {}: {reason}",
                        if moving { "move" } else { "copy" },
                        quote(src),
                        quote(&dst)
                    ),
                    _ => reason,
                };
                for line in msg.lines() {
                    status = d.error(line, 1)
                }
            }
        }
    }
    status
}
