//! apropos(1): search the names and summaries of the manual pages.
#![forbid(unsafe_code)]
use bu_man::command::Command;
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, process::ExitCode};

const COMMAND: Command = Command {
    name: "apropos",
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "apropos [OPTION...] KEYWORD...",
    help: "\
Search manual page names and summaries for each KEYWORD, a regular expression.

  -a, --and                list only pages that match every keyword
  -C, --config-file=FILE   read FILE instead of ~/.manpath
  -d, --debug              show how the search path was found
  -e, --exact              match whole names, and whole words of summaries
  -l, --long               do not shorten lines to the terminal's width
  -L, --locale=LOCALE      look first in this locale's pages
  -m, --systems=LIST       search other systems' pages
  -M, --manpath=PATH       search these hierarchies
  -r, --regex              keywords are regular expressions (the default)
  -s, --sections=LIST      search only these sections, such as 1:8
  -v, --verbose            warn when MANPATH replaces the configured path
  -w, --wildcard           keywords are shell patterns
  -?, --help               show this help and exit
      --usage              show the synopsis and exit
  -V, --version            show the version and exit
",
    options: &[
        Spec::new("and", Some('a'), Flag),
        Spec::new("config-file", Some('C'), Required),
        Spec::new("debug", Some('d'), Flag),
        Spec::new("exact", Some('e'), Flag),
        Spec::new("long", Some('l'), Flag),
        Spec::new("locale", Some('L'), Required),
        Spec::new("systems", Some('m'), Required),
        Spec::new("manpath", Some('M'), Required),
        Spec::new("regex", Some('r'), Flag),
        Spec::new("sections", Some('s'), Required),
        Spec::new("section", None, Required),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("wildcard", Some('w'), Flag),
        Spec::new("help", Some('?'), Flag),
        Spec::new("usage", None, Flag),
        Spec::new("version", Some('V'), Flag),
    ],
};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    bu_man::search::main(&COMMAND, true, argv)
}
