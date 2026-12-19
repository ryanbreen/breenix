#![forbid(unsafe_code)]
const LINK_HELP: &str = "Usage: readlink [OPTION]... FILE...
Print the target text of each symbolic link.
  -f --canonicalize  Resolve through a possibly missing leaf
  -e --canonicalize-existing  Require all components
  -m --canonicalize-missing  Allow absent components
  -n --no-newline  Omit the final newline   -z --zero  Use NUL separators
  -q --quiet -s --silent  Hide errors   -v --verbose  Report errors
  --help  Show usage   --version  Show the release
";
const LINK: &[Spec] = &[
    Spec::new("canonicalize", Some('f'), Arg::Flag),
    Spec::new("canonicalize-existing", Some('e'), Arg::Flag),
    Spec::new("canonicalize-missing", Some('m'), Arg::Flag),
    Spec::new("no-newline", Some('n'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("silent", Some('s'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: realpath [OPTION]... FILE...
Print absolute paths. By default the last component may be new.
  -e --canonicalize-existing  Require every component
  -m --canonicalize-missing  Permit missing directories   -E  Permit a new leaf
  -L --logical  Process .. first   -P --physical  Expand links first
  -s --strip --no-symlinks  Keep link names
  --relative-to=DIR  Start paths here   --relative-base=DIR  Limit relative output
  -q --quiet  Hide lookup errors   -z --zero  End names with NUL
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("canonicalize-existing", Some('e'), Arg::Flag),
    Spec::new("canonicalize-missing", Some('m'), Arg::Flag),
    Spec::new("canonicalize", Some('E'), Arg::Flag),
    Spec::new("logical", Some('L'), Arg::Flag),
    Spec::new("physical", Some('P'), Arg::Flag),
    Spec::new("strip", Some('s'), Arg::Flag),
    Spec::new("no-symlinks", None, Arg::Flag),
    Spec::new("relative-to", None, Arg::Required),
    Spec::new("relative-base", None, Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("realpath", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let link = name == "readlink";
    let table = if link { LINK } else { OPTIONS };
    let parsed = match bu_opt::getopt_long(table, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(if link { LINK_HELP } else { HELP }, 0),
            "version" => return diag.version(version, 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    if files.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let mut policy = Policy::Leaf;
    let mut raw = link;
    let mut quiet = link && std::env::var_os("POSIXLY_CORRECT").is_none();
    let mut logical = false;
    let mut strip = false;
    let mut newline = true;
    let mut zero = false;
    let mut base = None;
    let mut from = None;
    for o in parsed.options {
        match o.name {
            "canonicalize-existing" | "canonicalize-missing" | "canonicalize" => {
                let choice = match o.name {
                    "canonicalize-existing" => Policy::Existing,
                    "canonicalize-missing" => Policy::Missing,
                    _ => Policy::Leaf,
                };
                if link && !raw && choice != policy {
                    return diag.usage(
                        "the options for specifying how to canonicalize are mutually exclusive",
                        1,
                    );
                }
                raw = false;
                policy = choice
            }
            "logical" => {
                logical = true;
                strip = false
            }
            "physical" => {
                logical = false;
                strip = false
            }
            "strip" | "no-symlinks" => strip = true,
            "relative-to" => from = o.value,
            "relative-base" => base = o.value,
            "quiet" | "silent" => quiet = true,
            "verbose" => quiet = false,
            "no-newline" => newline = false,
            "zero" => zero = true,
            _ => {}
        }
    }
    if !newline && files.len() > 1 {
        diag.error("ignoring --no-newline with multiple arguments", 0);
        newline = true
    }
    let resolve = |s: &OsStr| canonical(Path::new(s), policy, logical, strip);
    let base = match base.map(resolve).transpose() {
        Ok(p) => p,
        Err(e) => return diag.error(bu_diag::file_error(&e), 1),
    };
    let from = match from.map(resolve).transpose() {
        Ok(p) => p.or_else(|| base.clone()),
        Err(e) => return diag.error(bu_diag::file_error(&e), 1),
    };
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            match if raw {
                fs::read_link(file)
            } else {
                resolve(file)
            } {
                Ok(mut path) => {
                    if let Some(root) = &from {
                        if base
                            .as_ref()
                            .is_none_or(|b| root.starts_with(b) && path.starts_with(b))
                        {
                            path = relative(root, &path)
                        }
                    }
                    out.write_all(path.as_os_str().as_bytes())?;
                    if zero || newline {
                        out.write_all(if zero { b"\0" } else { b"\n" })?
                    }
                }
                Err(e) => {
                    failed = true;
                    if !quiet {
                        diag.error(
                            format!(
                                "{}: {}",
                                String::from_utf8(
                                    bu_quote::Style::ShellEscape
                                        .quote_bytes(file.as_encoded_bytes())
                                )
                                .expect("shell escapes invalid bytes"),
                                bu_diag::file_error(&e)
                            ),
                            1,
                        );
                    }
                }
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Existing,
    Missing,
    Leaf,
}

pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let shared = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut p = PathBuf::new();
    for _ in from.components().skip(shared) {
        p.push("..")
    }
    p.extend(to.components().skip(shared));
    if p.as_os_str().is_empty() {
        p.push(".")
    }
    p
}
pub fn missing(path: &Path) -> io::Result<PathBuf> {
    canonical(path, Policy::Missing, false, false)
}

fn parts(p: &Path) -> VecDeque<OsString> {
    p.as_os_str()
        .as_bytes()
        .split(|&b| b == b'/')
        .map(|b| OsStr::from_bytes(b).to_owned())
        .collect()
}
fn canonical(path: &Path, policy: Policy, logical: bool, strip: bool) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::from_raw_os_error(2));
    }
    let mut path = std::env::current_dir()?.join(path);
    if logical {
        let mut clean = PathBuf::from("/");
        for c in path.components() {
            match c {
                std::path::Component::ParentDir => {
                    clean.pop();
                }
                std::path::Component::Normal(s) => clean.push(s),
                _ => {}
            }
        }
        path = clean
    }
    let mut pending = parts(&path);
    let mut result = PathBuf::from("/");
    let mut links = 0;
    while let Some(s) = pending.pop_front() {
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            result.pop();
            continue;
        }
        result.push(s);
        if strip && policy == Policy::Missing {
            continue;
        }
        match result.symlink_metadata() {
            Ok(m) if m.is_symlink() && !strip => {
                links += 1;
                if links > 40 {
                    if policy == Policy::Missing {
                        continue;
                    }
                    return Err(io::Error::from_raw_os_error(bu_sys::errno::ELOOP));
                }
                let target = fs::read_link(&result)?;
                if target.is_absolute() {
                    result = PathBuf::from("/")
                } else {
                    result.pop();
                }
                for c in parts(&target).into_iter().rev() {
                    pending.push_front(c)
                }
            }
            Ok(m)
                if !(policy == Policy::Missing
                    || pending.is_empty()
                    || m.is_dir()
                    || strip && m.is_symlink()) =>
            {
                return Err(io::Error::from_raw_os_error(20))
            }
            Ok(_) => {}
            Err(_) if policy == Policy::Missing => {}
            Err(e)
                if policy == Policy::Leaf
                    && e.kind() == io::ErrorKind::NotFound
                    && pending.iter().all(|x| x.is_empty()) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(result)
}
