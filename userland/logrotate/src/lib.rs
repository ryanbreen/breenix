use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "logrotate";
const HELP:&str="Usage: logrotate [-fdv] [-s STATE] [-l LOG] [--skip-state-lock | --wait-for-state-lock] CONFIG ...\nRotate numbered logs. -f forces rotation, -v explains decisions, and -d previews without changing files.";
const OPTIONS: &[Spec] = &[
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("debug", Some('d'), Arg::Flag),
    Spec::new("state", Some('s'), Arg::Required),
    Spec::new("skip-state-lock", None, Arg::Flag),
    Spec::new("wait-for-state-lock", None, Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("log", Some('l'), Arg::Required),
    Spec::new("mail", Some('m'), Arg::Required),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = write!(err, "{NAME}: ");
            let _ = err.write_all(e.as_encoded_bytes());
            let _ = writeln!(err);
            return ExitCode::FAILURE;
        }
    };
    for o in &p.options {
        match o.name {
            "help" | "usage" => return bu_sys::finish(NAME, writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    NAME,
                    writeln!(
                        io::stdout(),
                        "{NAME} (Breenix Wonderland) {}",
                        env!("CARGO_PKG_VERSION")
                    ),
                )
            }
            _ => (),
        }
    }
    match run(p) {
        Ok(n) => ExitCode::from(n),
        Err(e) => bu_sys::finish(NAME, Err(e)),
    }
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };

    if p.operands.is_empty() {
        return Err(io::Error::other("expected a configuration file"));
    }
    if has("mail") {
        return Err(io::Error::other("mail delivery unavailable"));
    }
    let opts = bu_cron::rotate::Options {
        state: std::path::Path::new(
            value("state").unwrap_or(OsStr::new("/var/lib/logrotate/status")),
        ),
        debug: has("debug"),
        verbose: has("verbose") || has("debug"),
        force: has("force"),
        wait: has("wait-for-state-lock"),
        skip: has("skip-state-lock"),
        log: value("log"),
    };
    match opts.execute(&p.operands) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            writeln!(io::stderr(), "error: state file is already locked")?;
            Ok(3)
        }
        result => result.map(|_| 0),
    }
}
