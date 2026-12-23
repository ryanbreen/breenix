//! lexgrog(1): show the names and summaries in manual pages' NAME sections.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    encoding, page,
    whatis::{self, Page},
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "lexgrog";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "lexgrog [OPTION...] FILE...",
    help: "\
Show each name and summary in the NAME section of the manual pages in FILEs.

  -c, --cat                 the files are formatted pages
  -d, --debug               accepted for compatibility
  -E, --encoding=ENCODING   the pages' character set
  -f, --filters             show the preprocessors a page needs
  -m, --man                 the files are page sources (the default)
  -w, --whatis              show the names and summaries (the default)
  -?, --help                show this help and exit
      --usage               show the synopsis and exit
  -V, --version             show the version and exit
",
    options: &[
        Spec::new("cat", Some('c'), Flag),
        Spec::new("debug", Some('d'), Flag),
        Spec::new("encoding", Some('E'), Required),
        Spec::new("filters", Some('f'), Flag),
        Spec::new("man", Some('m'), Flag),
        Spec::new("whatis", Some('w'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

fn cannot_open(file: &OsStr, error: &io::Error) {
    command::report(
        NAME,
        &command::message(&[
            b"can't open ",
            file.as_bytes(),
            b": ",
            bu_diag::file_error(error).as_bytes(),
        ]),
    );
}

fn read(file: &OsStr, formatted: bool, encoding: Option<&str>) -> Page {
    let text = if file == "-" {
        page::decompress(io::stdin().lock(), None)
    } else if formatted {
        page::read(Path::new(file))
    } else {
        let path = Path::new(file);
        match page::resolve(path, &page::hierarchy(path)) {
            Ok(Ok((_, text))) => Ok(text),
            Ok(Err(name)) => {
                command::report(
                    NAME,
                    &command::message(&[b"can't resolve ", name.as_bytes()]),
                );
                return Page::default();
            }
            Err(e) => Err(e),
        }
    };
    let text = match text {
        Ok(text) => encoding::text(&text, encoding),
        Err(e) => {
            cannot_open(file, &e);
            return Page::default();
        }
    };
    if formatted {
        whatis::formatted(&text)
    } else {
        whatis::manual(&text)
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match COMMAND.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if parsed.has("cat") && parsed.has("man") {
        return COMMAND.usage("-m -c: incompatible options");
    }
    if parsed.operands.is_empty() {
        return COMMAND.operands();
    }
    let encoding = parsed.last("encoding").and_then(OsStr::to_str);
    let filters = parsed.has("filters");
    let names = parsed.has("whatis") || !filters;
    let mut status = ExitCode::SUCCESS;
    let mut out = Vec::new();
    for file in &parsed.operands {
        let page = read(file, parsed.has("cat"), encoding);
        let mut label = file.as_bytes().to_vec();
        if page.entries.is_empty() {
            status = bu_diag::TROUBLE.into();
            out.extend_from_slice(&label);
            out.extend_from_slice(b": parse failed\n");
            continue;
        }
        if filters {
            let letters = if page.filters.is_empty() {
                "-"
            } else {
                &page.filters
            };
            label.extend_from_slice(format!(" ({letters})").as_bytes());
        }
        if !names {
            out.extend_from_slice(&label);
            out.push(b'\n');
            continue;
        }
        for entry in &page.entries {
            out.extend_from_slice(&label);
            out.extend_from_slice(format!(": \"{} - {}\"\n", entry.name, entry.summary).as_bytes());
        }
    }
    if io::stdout().write_all(&out).is_err() {
        return ExitCode::FAILURE;
    }
    status
}
