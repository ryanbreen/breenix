#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    env,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Usage: which [OPTION]... COMMAND...
Search PATH for executable files. A slash selects a path directly.
  -a, --all          Print every match
  --skip-dot         Ignore dot-prefixed search directories
  --skip-tilde       Ignore home matches and tilde search directories
  --show-dot         Keep a leading ./ on dot-relative results
  --show-tilde       Abbreviate the home directory for non-root users
  --tty-only         Apply following options only on a terminal
  -i, --read-alias, --read-functions   Shell input is unsupported
  --skip-alias, --skip-functions       Cancel the corresponding read
  --help             Print usage
  -v, -V, --version  Print the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("skip-dot", None, Arg::Flag),
    Spec::new("show-dot", None, Arg::Flag),
    Spec::new("skip-tilde", None, Arg::Flag),
    Spec::new("show-tilde", None, Arg::Flag),
    Spec::new("tty-only", None, Arg::Flag),
    Spec::new("read-alias", Some('i'), Arg::Flag),
    Spec::new("skip-alias", None, Arg::Flag),
    Spec::new("read-functions", None, Arg::Flag),
    Spec::new("skip-functions", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("which");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    let mut flags = Vec::new();
    let mut terminal_only = false;
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "tty-only" if !bu_sys::isatty_fd(1) => terminal_only = true,
            name if terminal_only && name != "all" => continue,
            name => flags.push(name),
        }
    }
    let has = |flag| flags.contains(&flag);
    for (read, skip) in [
        ("read-alias", "skip-alias"),
        ("read-functions", "skip-functions"),
    ] {
        if has(read) && !has(skip) {
            return diag.usage(format!("--{read} is not supported"), 1);
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("missing command", 1);
    }
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let abbreviate = has("show-tilde") && bu_sys::user_ids().0 != 0;
    let mut failures = 0u8;
    let result = bu_io::stdout(|out| {
        for arg in parsed.operands {
            let direct = arg.as_bytes().contains(&b'/');
            let mut found = false;
            let dirs = if direct {
                vec![PathBuf::new()]
            } else if path.is_empty() {
                vec![]
            } else {
                env::split_paths(&path).collect()
            };
            for dir in dirs {
                let candidate = dir.join(arg);
                let dot = (direct && candidate.is_relative() && !candidate.starts_with("~"))
                    || candidate.as_os_str().as_bytes().starts_with(b".")
                    || (!direct && dir.as_os_str().is_empty());
                if dot && has("skip-dot") {
                    continue;
                }
                let expanded = if let Ok(rest) = candidate.strip_prefix("~") {
                    if has("skip-tilde") {
                        continue;
                    }
                    let Some(root) = &home else { continue };
                    root.join(rest)
                } else {
                    candidate
                };
                if !expanded.is_file()
                    || bu_sys::check_access(
                        expanded.as_os_str().as_bytes(),
                        bu_sys::Access::EXECUTE,
                    )
                    .is_err()
                {
                    continue;
                }
                let absolute = if expanded.is_absolute() {
                    expanded
                } else {
                    env::current_dir()?.join(&expanded)
                };
                let mut normalized = PathBuf::new();
                for component in absolute.components() {
                    match component {
                        std::path::Component::ParentDir => {
                            normalized.pop();
                        }
                        std::path::Component::CurDir => {}
                        c => normalized.push(c),
                    }
                }
                let absolute = normalized;
                let under_home = home.as_ref().and_then(|h| absolute.strip_prefix(h).ok());
                if has("skip-tilde") && under_home.is_some() {
                    continue;
                }
                let display = match under_home {
                    Some(rest) if abbreviate => Path::new("~").join(rest),
                    _ if dot && has("show-dot") => Path::new(".").join(
                        absolute
                            .strip_prefix(env::current_dir()?)
                            .unwrap_or(&absolute),
                    ),
                    _ => absolute,
                };
                out.write_all(display.as_os_str().as_bytes())?;
                out.write_all(b"\n")?;
                found = true;
                if !has("all") {
                    break;
                }
            }
            if !found {
                failures = failures.saturating_add(1);
                let (missing, search) = if direct {
                    let pos = arg.as_bytes().iter().rposition(|&b| b == b'/').unwrap();
                    (&arg.as_bytes()[pos + 1..], &arg.as_bytes()[..pos.max(1)])
                } else {
                    (arg.as_bytes(), path.as_bytes())
                };
                let _ = io::stderr().lock().write_all(
                    &[b"which: no ".as_slice(), missing, b" in (", search, b")\n"].concat(),
                );
            }
        }
        Ok(())
    });
    diag.finish(result, failures)
}
