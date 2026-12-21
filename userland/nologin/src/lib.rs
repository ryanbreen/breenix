//! nologin(8): refuse a login politely. The shell options that a login
//! program or su may pass are accepted and ignored; any other option is a
//! usage error. Every outcome exits 1.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "nologin";
const HELP: &str = "\
Usage: nologin [options]

Politely refuse a login: print /etc/nologin.txt, or a short notice when
that file is absent, and exit 1.

Options:
 -c, --command COMMAND  ignored, as are the other shell options below
 -i, --interactive      ignored
 -l, --login            ignored
 -r, --restricted       ignored
     --init-file FILE   ignored
     --rcfile FILE      ignored
     --noprofile        ignored
     --norc             ignored
     --posix            ignored
 -h, --help             show this help and exit 1
 -V, --version          show the version and exit 1
";

const OPTIONS: [Spec; 11] = [
    Spec::new("command", Some('c'), Arg::Required),
    Spec::new("interactive", Some('i'), Arg::Flag),
    Spec::new("login", Some('l'), Arg::Flag),
    Spec::new("restricted", Some('r'), Arg::Flag),
    Spec::new("init-file", None, Arg::Required),
    Spec::new("rcfile", None, Arg::Required),
    Spec::new("noprofile", None, Arg::Flag),
    Spec::new("norc", None, Arg::Flag),
    Spec::new("posix", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let diag = bu_diag::Diagnostics(NAME);
    // Options act in order, so help or the version before a bad option wins.
    let (parsed, result) = bu_opt::getopt_partial(&OPTIONS, &args);
    for option in &parsed.options {
        match option.name {
            "help" => return diag.report_help(HELP, 1),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 1),
            _ => {}
        }
    }
    if let Err(reason) = result {
        return diag.usage_os(&reason, 1);
    }
    let mut out = io::stdout().lock();
    let written = match std::fs::File::open("/etc/nologin.txt") {
        Ok(mut file) => io::copy(&mut file, &mut out).map(drop),
        Err(_) => out.write_all(b"This account is currently not available.\n"),
    };
    diag.finish(written.and_then(|()| out.flush()), 1)
}
