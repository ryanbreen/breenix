//! mandb(8): create or update the index that apropos and whatis search.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    config::{self, Combined, Config},
    update::{Options, Updater},
};
use bu_opt::{Arg::*, Spec};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "mandb";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "mandb [OPTION...] [MANPATH]",
    help: "\
Create or update the manual page index of each hierarchy in MANPATH.

  -c, --create             build each index again from every page
  -C, --config-file=FILE   read FILE instead of ~/.manpath
  -d, --debug              show how the search path was found
  -f, --filename=FILE      update the entries of this page only
  -p, --no-purge           keep the entries of pages that are gone
  -q, --quiet              print no warnings and no progress
  -s, --no-straycats       do not index formatted pages without a source
  -t, --test               report pages with errors, and write nothing
  -u, --user-db            leave the system's indexes alone
  -?, --help               show this help and exit
      --usage              show the synopsis and exit
  -V, --version            show the version and exit
",
    options: &[
        Spec::new("create", Some('c'), Flag),
        Spec::new("config-file", Some('C'), Required),
        Spec::new("debug", Some('d'), Flag),
        Spec::new("filename", Some('f'), Required),
        Spec::new("no-purge", Some('p'), Flag),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("no-straycats", Some('s'), Flag),
        Spec::new("test", Some('t'), Flag),
        Spec::new("user-db", Some('u'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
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
    let options = Options {
        create: parsed.has("create"),
        keep: parsed.has("no-purge"),
        quiet: parsed.has("quiet"),
        stray: !parsed.has("no-straycats"),
        test: parsed.has("test"),
    };
    let silent = options.quiet || options.test;
    let root = bu_sys::user_ids().1 == 0;
    let user = parsed.has("user-db") || !root;
    if user && !parsed.has("user-db") && !silent {
        let _ = writeln!(
            io::stderr(),
            "Only the 'man' user can create or update system-wide databases; \
             acting as if the --user-db option was used."
        );
    }
    let config = match Config::read(NAME, parsed.last("config-file")) {
        Ok(config) => config,
        Err(status) => return status,
    };
    if parsed.has("debug") {
        let _ = io::stderr().write_all(config.trace.as_bytes());
    }
    let (paths, how) = match parsed.operands.first() {
        Some(list) => (config::split(list), None),
        None => config::search_path(
            &config,
            env::var_os("MANPATH").as_deref(),
            env::var_os("PATH").as_deref(),
        ),
    };
    if let Some(how) = how.filter(|_| !silent) {
        command::report(NAME, how.warning().as_bytes());
    }
    // The system's indexes cover every configured hierarchy, whatever PATH
    // the administrator has.
    let mut paths = paths;
    if !user && parsed.operands.is_empty() && how != Some(Combined::Ignoring) {
        for path in config.global() {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    let mut wanted: Vec<PathBuf> = Vec::new();
    for path in paths {
        match config::absolute(&path) {
            Ok(path) if user && config.is_system(&path) => (),
            Ok(path) if wanted.iter().any(|w| config::same(w, &path)) => (),
            Ok(path) => wanted.push(path),
            Err(e) => return bu_man_error(&e),
        }
    }
    let mut updater = Updater {
        command: NAME,
        config: &config,
        options,
        counts: Default::default(),
    };
    if let Some(file) = parsed.last("filename") {
        if let Err(e) = updater.file(Path::new(file), &wanted) {
            return bu_man_error(&e);
        }
    } else {
        for path in &wanted {
            updater.hierarchy(path);
        }
    }
    let counts = updater.counts;
    let status = if counts.failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    if silent {
        return status;
    }
    let mut report = vec![
        count(
            counts.directories,
            "man subdirectory contained newer manual pages.",
            "man subdirectories contained newer manual pages.",
        ),
        count(
            counts.pages,
            "manual page was added.",
            "manual pages were added.",
        ),
    ];
    if !parsed.has("filename") {
        if options.stray {
            report.push(count(
                counts.stray,
                "stray cat was added.",
                "stray cats were added.",
            ));
        }
        if !options.create && !options.keep {
            report.push(count(
                counts.purged,
                "old database entry was purged.",
                "old database entries were purged.",
            ));
        }
    }
    if writeln!(io::stdout(), "{}", report.join("\n")).is_err() {
        return ExitCode::FAILURE;
    }
    if options.create && !counts.written {
        let _ = writeln!(io::stderr(), "No databases created.");
    }
    status
}

fn bu_man_error(error: &io::Error) -> ExitCode {
    command::report(NAME, bu_diag::file_error(error).as_bytes());
    ExitCode::FAILURE
}
