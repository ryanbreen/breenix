use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = "Usage: mkdir [OPTION]... DIRECTORY...
Create directories. Existing directories are accepted with -p.
  -p --parents  Create missing ancestors   -m --mode=MODE  Set final permissions
  -v --verbose  Report creations   -Z --context[=LABEL]  Request security labels
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("parents", Some('p'), Arg::Flag),
    Spec::new("mode", Some('m'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("", Some('Z'), Arg::Flag),
    Spec::new("context", None, Arg::Optional),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
fn main() -> ExitCode {
    let name = "mkdir";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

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

    if files.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let mask = bu_sys::replace_umask(0);
    let mut mode = 0o777 & !mask;
    let mut parents = false;
    let mut verbose = false;
    for o in parsed.options {
        match o.name {
            "parents" => parents = true,
            "verbose" => verbose = true,
            "mode" => {
                let s = o.value.unwrap();
                let Some(m) = s.to_str().and_then(|v| permissions(v, mask)) else {
                    return diag.error(format!("invalid mode {}", bu_quote::locale(s)), 1);
                };
                mode = m
            }
            "context" if o.value.is_some() => {
                diag.error(
                    "warning: ignoring --context; it requires an SELinux/SMACK-enabled kernel",
                    0,
                );
            }
            _ => {}
        }
    }
    let mut reports = bu_diag::Reports::default();
    let mut status = ExitCode::SUCCESS;
    for file in files {
        let path = Path::new(file);
        let mut chain = vec![path];
        if parents {
            chain.extend(
                path.ancestors()
                    .skip(1)
                    .take_while(|p| !p.as_os_str().is_empty() && !p.is_dir()),
            )
        }
        for p in chain.into_iter().rev() {
            let bits = if p == path {
                mode
            } else {
                (0o777 & !mask) | 0o300
            };
            let special = bits & 0o7000 != 0;
            // Adding them needs the directory open for reading.
            let first = if special { bits | 0o400 } else { bits };
            match fs::DirBuilder::new().mode(first).create(p) {
                Ok(()) => {
                    if special {
                        if let Err(e) = set_special(p, bits) {
                            status = diag.error(
                                format!(
                                    "cannot set permissions of {}: {}",
                                    bu_quote::locale(p),
                                    bu_diag::file_error(&e)
                                ),
                                1,
                            );
                        }
                    }
                    if verbose {
                        reports.line(format_args!(
                            "mkdir: created directory {}",
                            bu_quote::diagnostic(p)
                        ))
                    }
                }
                Err(e)
                    if parents && e.kind() == std::io::ErrorKind::AlreadyExists && p.is_dir() => {}
                Err(e) => {
                    let e = if parents && p != path && e.kind() == io::ErrorKind::AlreadyExists {
                        io::Error::from_raw_os_error(20)
                    } else {
                        e
                    };
                    status = diag.error(
                        format!(
                            "cannot create directory {}: {}",
                            bu_quote::locale(p),
                            bu_diag::file_error(&e)
                        ),
                        1,
                    );
                    break;
                }
            }
        }
    }
    reports.finish(&diag, status)
}
use std::{fs, io, os::unix::fs::*, path::Path};

/// Directory creation can discard special bits. Add them through a descriptor, so that a
/// link put in the directory's place is not followed, and keep an inherited
/// set-group-ID bit.
fn set_special(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = 0x100000 | 0x100; // O_DIRECTORY | O_NOFOLLOW
    #[cfg(not(target_os = "macos"))]
    const FLAGS: i32 = (bu_sys::OpenFlags::DIRECTORY | bu_sys::OpenFlags::NOFOLLOW) as i32;
    let made = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FLAGS)
        .open(path)?;
    let inherited = made.metadata()?.mode() & 0o2000;
    made.set_permissions(fs::Permissions::from_mode(mode | inherited))
}

fn permissions(text: &str, mask: u32) -> Option<u32> {
    if let Ok(m) = u32::from_str_radix(text.strip_prefix('=').unwrap_or(text), 8) {
        return (m <= 0o7777).then_some(m);
    }
    // Symbolic changes start from a=rwx. A lone +t keeps the default access bits.
    let mut mode = if text == "+t" { 0o777 & !mask } else { 0o777 };
    for clause in text.split(',') {
        let mut chars = clause.chars().peekable();
        let mut who = 0;
        while let Some(c) = chars.peek() {
            who |= match c {
                'a' => 0o7777,
                'u' => 0o4700,
                'g' => 0o2070,
                'o' => 0o1007,
                _ => break,
            };
            chars.next();
        }
        chars.peek()?;
        while let Some(op) = chars.next() {
            let mut bits = 0;
            let mut copy = false;
            while let Some(&c) = chars.peek() {
                if matches!(c, '+' | '-' | '=') {
                    break;
                }
                if copy {
                    return None;
                }
                bits |= match c {
                    'r' => 0o444,
                    'w' => 0o222,
                    'x' | 'X' => 0o111,
                    's' => 0o6000,
                    't' => 0o1000,
                    'u' | 'g' | 'o' if bits == 0 => {
                        copy = true;
                        let shift = match c {
                            'u' => 6,
                            'g' => 3,
                            _ => 0,
                        };
                        ((mode >> shift) & 7) * 0o111
                    }
                    _ => return None,
                };
                chars.next();
            }
            bits &= if who == 0 { !mask } else { who };
            match op {
                '=' => mode = (mode & !who & if who == 0 { 0 } else { 0o7777 }) | bits,
                '+' => mode |= bits,
                '-' => mode &= !bits,
                _ => return None,
            }
        }
    }
    Some(mode)
}
