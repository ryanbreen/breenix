use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "anacron";
const HELP:&str="Usage: anacron [-fusndqT] [-t TABLE] [-S SPOOL] [JOB ...]\nCheck with -T, update stamps with -u, or run overdue jobs. -f forces, -n skips delays, -s serializes, -d stays attached, and -q silences progress.";
const OPTIONS: &[Spec] = &[
    Spec::new("f", Some('f'), Arg::Flag),
    Spec::new("u", Some('u'), Arg::Flag),
    Spec::new("s", Some('s'), Arg::Flag),
    Spec::new("n", Some('n'), Arg::Flag),
    Spec::new("d", Some('d'), Arg::Flag),
    Spec::new("q", Some('q'), Arg::Flag),
    Spec::new("t", Some('t'), Arg::Required),
    Spec::new("T", Some('T'), Arg::Flag),
    Spec::new("S", Some('S'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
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

    let jobs = bu_cron::anacron::parse(&std::fs::read(
        value("t").unwrap_or(OsStr::new("/etc/anacrontab")),
    )?)?;
    if has("T") {
        return Ok(0);
    }
    if !has("d") && !has("u") {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut c = Command::new(std::env::current_exe()?);
        c.arg0(NAME)
            .arg("-d")
            .args(std::env::args_os().skip(1))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        bu_sys::launch::new_session(&mut c, false);
        c.spawn()?;
        return Ok(0);
    }
    let opts = bu_cron::anacron::Options {
        spool: std::path::Path::new(value("S").unwrap_or(OsStr::new("/var/spool/anacron"))),
        patterns: &p.operands,
        update: has("u"),
        force: has("f"),
        serial: has("s") || has("n"),
        now: has("n"),
        quiet: has("q"),
    };
    opts.execute(jobs)?;
    Ok(0)
}
