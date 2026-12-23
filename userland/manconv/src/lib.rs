//! manconv(1): convert a manual page from one character set to another.
#![forbid(unsafe_code)]
use bu_man::{
    command::{self, Command, Values},
    encoding::{self, Failure, Missing},
    page,
};
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "manconv";
const COMMAND: Command = Command {
    name: NAME,
    version: env!("CARGO_PKG_VERSION"),
    synopsis: "manconv [OPTION...] [-f CODE[:CODE...]] -t CODE [FILE]",
    help: "\
Convert a manual page, FILE or standard input, to the character set CODE.

  -d, --debug            accepted for compatibility
  -f, --from-code=LIST   the page's possible sets, tried in order (UTF-8)
  -q, --quiet            do not report text that no set fits
  -t, --to-code=CODE     the set to write, with //IGNORE or //TRANSLIT
  -?, --help             show this help and exit
      --usage            show the synopsis and exit
  -V, --version          show the version and exit
",
    options: &[
        Spec::new("debug", Some('d'), Flag),
        Spec::new("from-code", Some('f'), Required),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("to-code", Some('t'), Required),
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
    if parsed.operands.len() > 1 {
        return COMMAND.operands();
    }
    let Some(to) = parsed.last("to-code") else {
        return COMMAND.usage("must specify an output encoding");
    };
    let to = to.to_string_lossy();
    let from = parsed
        .last("from-code")
        .map(|list| list.to_string_lossy())
        .unwrap_or_default();
    let mut from: Vec<&str> = from.split(':').filter(|c| !c.is_empty()).collect();
    if from.is_empty() {
        from.push("UTF-8");
    }
    let text = match parsed.operands.first() {
        Some(file) => page::read(Path::new(file)).map_err(|e| (file.as_bytes(), e)),
        None => page::decompress(io::stdin().lock(), None).map_err(|e| (b"-".as_slice(), e)),
    };
    let text = match text {
        Ok(text) => text,
        Err((file, _)) => {
            command::report(NAME, &command::message(&[b"can't open ", file]));
            return ExitCode::FAILURE;
        }
    };
    let report = |failure: &Failure| command::report(NAME, failure.to_string().as_bytes());
    match encoding::convert(&text, &from, &to, Missing::Approximate, report) {
        Ok(text) => match io::stdout().write_all(&text) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        Err(failure) => {
            // An unknown set is a mistake in the command, so it is reported
            // even with -q.
            if !parsed.has("quiet") || matches!(failure, Failure::Unsupported { .. }) {
                report(&failure);
            }
            bu_diag::TROUBLE.into()
        }
    }
}
