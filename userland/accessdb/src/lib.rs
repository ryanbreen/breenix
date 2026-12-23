//! accessdb(8): list the contents of a manual page index.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    config::Config,
    index::{Entry, Index},
    name, search,
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "accessdb";
const DEFAULT: &str = "/var/cache/man/index.db";
/// The listing's layout is the one man-db's format 2.5.0 has.
const LAYOUT: &str = "2.5.0";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "accessdb [OPTION...] [INDEX]",
    help: "\
List the entries of a manual page INDEX (/var/cache/man/index.db by default).

  -d, --debug     show the configuration read
  -?, --help      show this help and exit
      --usage     show the synopsis and exit
  -V, --version   show the version and exit
",
    options: &[
        Spec::new("debug", Some('d'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

fn dash(field: &str) -> &str {
    if field.is_empty() {
        "-"
    } else {
        field
    }
}

/// `key -> "NAME EXT SECTION SECONDS NANOSECONDS KIND POINTER FILTERS
/// COMPRESSION SUMMARY"`, with a dash for an empty field and for a name that
/// is the key.
fn row(key: &str, entry: &Entry, alone: bool) -> String {
    let name = if alone && entry.name != key {
        &entry.name
    } else {
        "-"
    };
    format!(
        "{key} -> \"{name} {} {} {} {} {} {} {} {} {}\"\n",
        entry.extension,
        entry.section,
        entry.modified.0,
        entry.modified.1,
        entry.kind.letter(),
        dash(&entry.pointer),
        dash(&entry.filters),
        dash(&entry.compression),
        entry.summary,
    )
}

pub fn listing(index: &Index) -> String {
    let keyed = search::keyed(index);
    let mut rows = vec![(
        "$version$".to_owned(),
        format!("$version$ -> \"{LAYOUT}\"\n"),
    )];
    // A name with several entries has a row of its own that lists them.
    let mut groups: Vec<(String, String)> = Vec::new();
    for (key, entry) in &keyed {
        let lower = entry.name.to_lowercase();
        let alone = *key == lower;
        rows.push((key.clone(), row(key, entry, alone)));
        if alone {
            continue;
        }
        let member = format!(" {} {}", entry.name, entry.extension);
        match groups.iter_mut().find(|(name, _)| *name == lower) {
            Some((_, members)) => members.push_str(&member),
            None => groups.push((lower, member)),
        }
    }
    for (name, members) in groups {
        let mut text = String::new();
        let _ = writeln!(text, "{name} -> \"{members}\"");
        rows.push((name, text));
    }
    rows.sort();
    rows.into_iter().map(|(_, text)| text).collect()
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match COMMAND.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if parsed.operands.len() > 1 {
        return COMMAND.operands();
    }
    if parsed.has("debug") {
        if let Ok(config) = Config::load(None) {
            let _ = io::stderr().write_all(config.trace.as_bytes());
        }
    }
    let path = parsed
        .operands
        .first()
        .copied()
        .unwrap_or(OsStr::new(DEFAULT));
    match Index::read(Path::new(path)) {
        Ok(index) => match io::stdout().write_all(&name::encode(&listing(&index))) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Err(e) => {
            command::report(
                NAME,
                &command::message(&[
                    b"can't open ",
                    path.as_bytes(),
                    b" for reading: ",
                    bu_diag::file_error(&e).as_bytes(),
                ]),
            );
            bu_diag::TROUBLE.into()
        }
    }
}
