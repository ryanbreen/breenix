//! exch(1): exchange two paths atomically with renameat2(2)'s
//! RENAME_EXCHANGE (Breenix need K46). The diagnostics follow util-linux
//! 2.41.5's exch as observed in the pinned capture image.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: exch [OPTION] PATH1 PATH2
Swap the files that PATH1 and PATH2 name, in one step: each name then
names what the other did. Both must exist on the same filesystem.
  -h, --help     show this help and exit
  -V, --version  show the version and exit
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("exch");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let [old, new] = parsed.operands[..] else {
        let reason = if parsed.operands.len() < 2 {
            "too few arguments"
        } else {
            "too many arguments"
        };
        return diag.usage(reason, 1);
    };
    match bu_sys::storage::exchange(Path::new(old), Path::new(new)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = err
                .write_all(b"exch: failed to exchange \"")
                .and_then(|_| err.write_all(old.as_bytes()))
                .and_then(|_| err.write_all(b"\" and \""))
                .and_then(|_| err.write_all(new.as_bytes()))
                .and_then(|_| writeln!(err, "\": {}", bu_diag::file_error(&e)));
            ExitCode::FAILURE
        }
    }
}
