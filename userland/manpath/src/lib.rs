//! manpath(1): show the search path for manual pages.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    config::{self, Config},
};
use bu_opt::{Arg::*, Spec};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

const NAME: &str = "manpath";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "manpath [OPTION...]",
    help: "\
Show the hierarchies that are searched for manual pages.

  -c, --catpath            show where their indexes and formatted pages are
  -C, --config-file=FILE   read FILE instead of ~/.manpath
  -d, --debug              show the configuration read
  -g, --global             show every hierarchy MANDB_MAP names
  -m, --systems=LIST       show other systems' hierarchies
  -q, --quiet              do not warn that MANPATH is set
  -?, --help               show this help and exit
      --usage              show the synopsis and exit
  -V, --version            show the version and exit
",
    options: &[
        Spec::new("catpath", Some('c'), Flag),
        Spec::new("config-file", Some('C'), Required),
        Spec::new("debug", Some('d'), Flag),
        Spec::new("global", Some('g'), Flag),
        Spec::new("systems", Some('m'), Required),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match COMMAND.parse(&args) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if !parsed.operands.is_empty() {
        return COMMAND.usage("Too many arguments");
    }
    let config = match Config::read(NAME, parsed.last("config-file")) {
        Ok(config) => config,
        Err(status) => return status,
    };
    if parsed.has("debug") {
        let _ = io::stderr().write_all(config.trace.as_bytes());
    }
    let mut paths = if parsed.has("global") {
        config.global()
    } else {
        let manpath = env::var_os("MANPATH").filter(|v| !v.is_empty());
        let path = env::var_os("PATH");
        if path.is_none() && manpath.is_none() && !parsed.has("quiet") {
            command::report(NAME, b"warning: $PATH not set");
        }
        let (paths, how) = config::search_path(&config, manpath.as_deref(), path.as_deref());
        if let Some(how) = how.filter(|_| !parsed.has("quiet")) {
            command::report(NAME, how.warning().as_bytes());
        }
        // SYSTEM stands in for -m, unless MANPATH is set.
        let system = env::var_os("SYSTEM").filter(|_| manpath.is_none());
        match parsed.last("systems").or(system.as_deref()) {
            Some(systems) => config::systems(&paths, systems),
            None => paths,
        }
    };
    if parsed.has("catpath") {
        paths = paths
            .iter()
            .map(|p| config.cache(p))
            .collect::<Vec<PathBuf>>();
    }
    let mut line = config::join(&paths);
    line.push(b'\n');
    match io::stdout().write_all(&line) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
