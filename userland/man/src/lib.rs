//! man(1), manpath(5), apropos(1) and whatis(1). Only uncompressed pages
//! and the image builder's tab-separated NAME index are installed here.
#![forbid(unsafe_code)]
mod pager;

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_regex::{Options, Regex};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, IsTerminal, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::PathBuf,
    process::ExitCode,
};

const HELP: &str = "Usage: man [OPTION]... [SECTION] PAGE...
Read a page, for example man 5 passwd. Search directories in MANPATH order.
  -a, --all       show each matching page
  -f, --whatis    look up exact names in the index
  -k, --apropos   search names and descriptions by regular expression
  -h, --help      show this guide
  -V, --version   identify this build
Set PAGER to a command and arguments for terminal output.
";
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("whatis", Some('f'), Arg::Flag),
    Spec::new("apropos", Some('k'), Arg::Flag),
    Spec::new("troff", Some('t'), Arg::Flag),
    Spec::new("html", Some('H'), Arg::Optional),
    Spec::new("gxditview", Some('X'), Arg::Optional),
    Spec::new("ditroff", Some('Z'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
// man(1) exit status and section search order for the numbered sections.
const NO_MATCH: u8 = 16;
const SECTIONS: &[&str] = &["1", "8", "2", "3", "5", "4", "9", "6", "7"];

fn paths() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for mut root in env::split_paths(&env::var_os("MANPATH").unwrap_or_default()) {
        if root.as_os_str().is_empty() {
            root = PathBuf::from("/usr/share/man");
        }
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

fn search(roots: &[PathBuf], queries: &[&OsStr], keyword: bool) -> io::Result<u8> {
    let options = Options {
        icase: true,
        ..Options::default()
    };
    let patterns = if keyword {
        queries
            .iter()
            .map(|q| Regex::new_bytes(q.as_bytes(), options))
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?
    } else {
        vec![]
    };
    let mut found = vec![false; queries.len()];
    let mut out = io::stdout().lock();
    for root in roots {
        let data = match fs::read(root.join("whatis")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for row in data.split(|&c| c == b'\n').filter(|s| !s.is_empty()) {
            let mut fields = row.split(|&c| c == b'\t');
            let (Some(name), Some(section), Some(summary), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(io::Error::other("invalid whatis index"));
            };
            let mut display_name = None;
            for (i, query) in queries.iter().enumerate() {
                let matches = if keyword {
                    patterns[i].is_match_bytes(name).map_err(io::Error::other)?
                        || patterns[i]
                            .is_match_bytes(summary)
                            .map_err(io::Error::other)?
                } else {
                    query.as_bytes().eq_ignore_ascii_case(name)
                };
                if matches {
                    found[i] = true;
                    display_name.get_or_insert(if keyword { name } else { query.as_bytes() });
                }
            }
            if let Some(name) = display_name {
                let label = [name, b" (", section, b")"].concat();
                out.write_all(&label)?;
                // bcapture --linux exact and keyword: separator in column 22.
                write!(
                    out,
                    "{:width$}- ",
                    "",
                    width = 21usize.saturating_sub(bu_roff::columns(&label)).max(1)
                )?;
                out.write_all(summary)?;
                writeln!(out)?;
            }
        }
    }
    for (query, &hit) in queries.iter().zip(&found) {
        if !hit {
            io::stderr().write_all(&[query.as_bytes(), b": nothing appropriate.\n"].concat())?;
        }
    }
    Ok(if found.contains(&true) { 0 } else { NO_MATCH })
}

fn pages(roots: &[PathBuf], mut names: &[&OsStr], all: bool) -> io::Result<u8> {
    let section = if names.len() > 1
        && names[0].as_bytes().first().is_some_and(u8::is_ascii_digit)
        && names[0].as_bytes().iter().all(u8::is_ascii_alphanumeric)
    {
        let s = names[0].to_str().unwrap();
        names = &names[1..];
        Some(s)
    } else {
        None
    };
    let tty = io::stdout().is_terminal();
    // man(1) MANWIDTH, then terminal width. The section capture reserves
    // the final column to avoid wrapping at the edge of the terminal.
    let width = env::var("MANWIDTH")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&n| n > 0)
        .or_else(|| {
            tty.then(|| bu_sys::terminal_columns(io::stdout().as_fd()))
                .flatten()
                .filter(|&n| n > 0)
        })
        .unwrap_or(80)
        .saturating_sub(1);
    let ascii = env::var_os("TERM").is_some_and(|v| v == "breenix");
    let sections = if section.is_some() {
        section.as_slice()
    } else {
        SECTIONS
    };
    let mut result = 0;
    for name in names {
        let mut found = false;
        'lookup: for root in roots {
            for &s in sections {
                if name.as_bytes().contains(&b'/') {
                    break 'lookup;
                }
                let mut file = OsString::from(name);
                file.push(".");
                file.push(s);
                let page = match fs::read(root.join(format!("man{s}")).join(file)) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    other => other?,
                };
                let data = bu_roff::render(&page, width.into(), ascii);
                if tty {
                    pager::display(&data)?;
                } else {
                    io::stdout().write_all(&data)?;
                }
                found = true;
                if !all {
                    break 'lookup;
                }
            }
        }
        if !found {
            let mut err = io::stderr().lock();
            err.write_all(b"No manual entry for ")?;
            err.write_all(name.as_bytes())?;
            if let Some(s) = section {
                write!(err, " in section {s}")?;
            }
            writeln!(err)?;
            result = NO_MATCH;
        }
    }
    Ok(result)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("man");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut all = false;
    let mut index = None;
    for option in parsed.options {
        match option.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "all" => all = true,
            "whatis" | "apropos" => {
                let keyword = option.name == "apropos";
                if index.replace(keyword).is_some_and(|prev| prev != keyword) {
                    return diag.usage("-f and -k cannot be combined", 1);
                }
            }
            device => {
                let short = match device {
                    "troff" => 't',
                    "html" => 'H',
                    "gxditview" => 'X',
                    "ditroff" => 'Z',
                    _ => unreachable!(),
                };
                return diag.error(
                    format_args!("-{short}: unsupported output device (terminal output only)"),
                    1,
                );
            }
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("specify a page or search term", 1);
    }
    let result = match index {
        Some(keyword) => search(&paths(), &parsed.operands, keyword),
        None => pages(&paths(), &parsed.operands, all),
    };
    match result {
        Ok(code) => code.into(),
        Err(e) => diag.error(e, 1),
    }
}
