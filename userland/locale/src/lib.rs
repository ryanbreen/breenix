#![forbid(unsafe_code)]
pub mod database;
mod defaults;

use bu_locale::charset::{self, Charset};
use bu_opt::{Arg, Spec};
use database::{Database, ARCHIVE, CATEGORIES, SYSTEM};
use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("all-locales", Some('a'), Arg::Flag),
    Spec::new("charmaps", Some('m'), Arg::Flag),
    Spec::new("category-name", Some('c'), Arg::Flag),
    Spec::new("keyword-name", Some('k'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const USAGE: &str = "Usage: locale [-av] [-m] [-ck] [NAME ...]\n";
const HELP: &str = "Usage: locale [-av] [-m] [-ck] [NAME ...]
Read locale settings. NAME can be a category or one of its keywords.
  -a, --all-locales    list available locales
  -m, --charmaps       show character maps
  -v, --verbose        include identification details with -a
  -c, --category-name  label each request with its category
  -k, --keyword-name   label each value with its keyword
  -?, --help           describe the options
      --usage          show the synopsis
  -V, --version        print the release
";

/// These three commands use the two-part diagnostic of the argp interface.
pub fn option_error(prog: &str, reason: &OsStr) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = write!(err, "{prog}: ")
        .and_then(|_| err.write_all(reason.as_bytes()))
        .and_then(|_| {
            writeln!(
                err,
                "\nTry \x60{prog} --help' or \x60{prog} --usage' for more information."
            )
        });
    64.into()
}

fn variable(name: &str) -> OsString {
    env::var_os(name).unwrap_or_default()
}
fn current(category: &str) -> (OsString, bool) {
    for key in ["LC_ALL", category, "LANG"] {
        let value = variable(key);
        if !value.is_empty() {
            return (value, key == category);
        }
    }
    ("C".into(), false)
}
fn settings(out: &mut impl Write) -> io::Result<()> {
    for &key in ["LANG", "LANGUAGE"]
        .iter()
        .chain(CATEGORIES)
        .chain(["LC_ALL"].iter())
    {
        let (value, explicit) = if CATEGORIES.contains(&key) {
            current(key)
        } else {
            (variable(key), true)
        };
        write!(out, "{key}=")?;
        if !explicit {
            out.write_all(b"\"")?
        }
        for &b in value.as_bytes() {
            if matches!(b, b'$' | b'\x60' | b'"' | b'\\')
                || (explicit && b" \t;|&()<>*?[]'".contains(&b))
            {
                out.write_all(b"\\")?
            }
            out.write_all(&[b])?;
        }
        if !explicit {
            out.write_all(b"\"")?
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn codeset(name: &OsStr) -> &'static str {
    name.as_bytes()
        .split(|&b| b == b'.')
        .nth(1)
        .and_then(|s| s.split(|&b| b == b'@').next())
        .and_then(|v| std::str::from_utf8(v).ok())
        .and_then(Charset::parse)
        .unwrap_or(Charset::Ascii)
        .name()
}
pub fn current_codeset() -> OsString {
    let (name, _) = current("LC_CTYPE");
    if name == "C"
        || name == "POSIX"
        || name.eq_ignore_ascii_case("C.UTF-8")
        || name.eq_ignore_ascii_case("C.utf8")
    {
        return codeset(&name).into();
    }
    let db = archive();
    let data = database::load(&name, "LC_CTYPE", &db);
    data.get(b"charmap".as_slice())
        .map(|v| OsStr::from_bytes(v).to_owned())
        .unwrap_or_else(|| codeset(&name).into())
}
fn archive() -> Database {
    database::read(&Path::new(SYSTEM).join(ARCHIVE)).unwrap_or_default()
}
fn installed(out: &mut impl Write, db: &Database, verbose: bool) -> io::Result<()> {
    let mut names = BTreeSet::from([OsString::from("C"), "C.utf8".into(), "POSIX".into()]);
    names.extend(db.keys().map(|k| OsStr::from_bytes(k).to_owned()));
    let paths = env::var_os("LOCPATH");
    for dir in paths
        .iter()
        .flat_map(env::split_paths)
        .chain([SYSTEM.into()])
    {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if database::read(&entry.path().join("LC_CTYPE")).is_ok_and(|data| !data.is_empty()) {
                names.insert(entry.file_name());
            }
        }
    }
    for name in names {
        out.write_all(name.as_bytes())?;
        out.write_all(b"\n")?;
        if verbose {
            for (key, value) in database::load(&name, "LC_IDENTIFICATION", db) {
                out.write_all(
                    &[b"    ", key.as_slice(), b" = ", value.as_slice(), b"\n"].concat(),
                )?;
            }
        }
    }
    Ok(())
}

fn query(
    out: &mut impl Write,
    name: &OsStr,
    db: &Database,
    category_name: bool,
    keyword: bool,
) -> io::Result<()> {
    for &category in CATEGORIES {
        let fields = defaults::fields(category);
        let all = name == category;
        if !all && !fields.iter().any(|&(key, _)| name == key) {
            continue;
        }
        let (selected, _) = current(category);
        let mut data = database::load(&selected, category, db);
        let map = data
            .remove(b"charmap".as_slice())
            .unwrap_or_else(|| codeset(&selected).as_bytes().to_vec());
        if map == b"UTF-8" {
            data.insert(b"ctype-mb-cur-max".to_vec(), b"6".to_vec());
        }
        for (source, target) in [
            ("decimal_point", "numeric-decimal-point-wc"),
            ("thousands_sep", "numeric-thousands-sep-wc"),
        ] {
            if let Some(s) = data.get(source.as_bytes()) {
                let cp = std::str::from_utf8(&map)
                    .ok()
                    .and_then(Charset::parse)
                    .and_then(|cs| cs.decode(s).ok())
                    .map_or(0, |(c, _)| c as u32);
                data.insert(target.as_bytes().to_vec(), cp.to_string().into_bytes());
            }
        }
        if category_name {
            writeln!(out, "{category}")?;
        }
        for &(key, default) in fields {
            if !all && name != key {
                continue;
            }
            let quoted = keyword && !default.starts_with('#');
            let fallback = if default == "@" {
                &map[..]
            } else {
                default.trim_start_matches('#').as_bytes()
            };
            let value = data.get(key.as_bytes()).map_or(fallback, Vec::as_slice);
            if keyword {
                write!(out, "{key}=")?;
            }
            if quoted {
                out.write_all(b"\"")?;
            }
            out.write_all(value)?;
            if quoted {
                out.write_all(b"\"")?;
            }
            out.write_all(b"\n")?;
        }
        return Ok(());
    }
    Err(io::Error::other(format!("unknown name {name:?}")))
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("locale");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return option_error("locale", &e),
    };
    let has = |key| p.options.iter().any(|o| o.name == key);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("usage") {
        return diag.help(USAGE, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    diag.finish(
        bu_diag::stdout(|out| {
            if has("charmaps") {
                for name in charset::names() {
                    writeln!(out, "{name}")?;
                }
                return Ok(());
            }
            if has("all-locales") {
                return installed(out, &archive(), has("verbose"));
            }
            if p.operands.is_empty() {
                return settings(out);
            }
            let db = archive();
            for name in &p.operands {
                query(out, name, &db, has("category-name"), has("keyword-name"))?;
            }
            Ok(())
        }),
        0,
    )
}

#[test]
fn unknown_keyword_is_an_error() {
    let error = query(
        &mut Vec::new(),
        OsStr::new("bogus"),
        &Database::new(),
        false,
        true,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "unknown name \"bogus\"");
}
