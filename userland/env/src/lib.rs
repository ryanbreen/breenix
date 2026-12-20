//! Run a program with an edited environment or print the resulting records.
#![forbid(unsafe_code)]
mod signals;
mod split;

use bu_diag::{Diagnostics, CANNOT_EXECUTE, INTERNAL_ERROR, NOT_FOUND};
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

const HELP: &str = "Usage: env [OPTION]... [-] [NAME=VALUE]... [COMMAND [ARG]...]
Run COMMAND with the edits below, or display the edited environment.
  -i, --ignore-environment  Begin empty (also selected by -)
  -u, --unset=NAME          Remove NAME before assignments
      --env0-from=FILE      Load NUL-separated assignments (- reads stdin)
  -0, --null                Separate output records with a zero byte
  -C, --chdir=DIR           Start COMMAND in DIR
  -a, --argv0=ARG           Supply ARG as COMMAND's first argument
  -S, --split-string=TEXT   Insert words parsed from TEXT here
  -v, --debug               Trace edits and execution to stderr
      --block-signal[=LIST]    Mask delivery of signals
      --ignore-signal[=LIST]   Discard signals
      --default-signal[=LIST]  Restore default actions and unmask signals
      --list-signal-handling   Report masked and ignored signals
      --help, --version     Display usage or version
Signal lists use comma-separated names or numbers. Omit LIST to select all.
";
const DIAG: Diagnostics<'static> = Diagnostics("env");
const OPTIONS: &[Spec] = &[
    Spec::new("ignore-environment", Some('i'), Arg::Flag),
    Spec::new("null", Some('0'), Arg::Flag),
    Spec::new("unset", Some('u'), Arg::Required),
    Spec::new("chdir", Some('C'), Arg::Required),
    Spec::new("argv0", Some('a'), Arg::Required),
    Spec::new("split-string", Some('S'), Arg::Required),
    Spec::new("debug", Some('v'), Arg::Flag),
    Spec::new("env0-from", None, Arg::Required),
    Spec::new("block-signal", None, Arg::Optional),
    Spec::new("default-signal", None, Arg::Optional),
    Spec::new("ignore-signal", None, Arg::Optional),
    Spec::new("list-signal-handling", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

#[derive(Default)]
struct Settings {
    clear: bool,
    null: bool,
    debug: bool,
    directory: Option<OsString>,
    argv0: Option<OsString>,
    unset: Vec<OsString>,
    files: Vec<OsString>,
    signals: signals::Signals,
}

type Environment = Vec<(OsString, Option<OsString>)>;

fn assign(vars: &mut Environment, record: &[u8]) {
    let mut parts = record.splitn(2, |&b| b == b'=');
    let key = parts.next().unwrap_or_default();
    let value = parts.next().map(|s| OsString::from_vec(s.to_vec()));
    if let Some(pair) = vars.iter_mut().find(|(k, _)| k.as_bytes() == key) {
        pair.1 = value;
    } else {
        vars.push((OsString::from_vec(key.to_vec()), value));
    }
}
fn trace(prefix: &str, word: &std::ffi::OsStr) {
    let _ = io::stderr()
        .lock()
        .write_all(&[prefix.as_bytes(), word.as_bytes(), b"\n"].concat());
}
fn locale(word: &std::ffi::OsStr) -> String {
    String::from_utf8(Style::Locale.quote_bytes(word.as_bytes()))
        .expect("locale quoting escapes invalid bytes")
}

fn read_file(name: &std::ffi::OsStr) -> io::Result<Vec<u8>> {
    if name == "-" {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        Ok(bytes)
    } else {
        std::fs::read(name)
    }
}

impl Settings {
    fn environment(&self, assignments: &[OsString]) -> Result<Environment, String> {
        let mut vars = Environment::new();
        if self.clear {
            if self.debug {
                eprintln!("cleaning environ");
            }
        } else {
            vars.extend(env::vars_os().map(|(k, v)| (k, Some(v))));
        }
        if let Some(file) = self.files.last() {
            let bytes = read_file(file).map_err(|e| {
                format!(
                    "cannot read {}: {}",
                    bu_quote::diagnostic(file),
                    bu_diag::file_error(&e)
                )
            })?;
            if !bytes.is_empty() && !bytes.ends_with(&[0]) {
                return Err("file must end with a NUL byte".into());
            }
            for record in bytes.split(|&b| b == 0).filter(|r| !r.is_empty()) {
                assign(&mut vars, record);
            }
        }
        for name in &self.unset {
            if name.as_bytes().contains(&b'=') || name.is_empty() {
                return Err(format!("cannot unset {}: Invalid argument", locale(name)));
            }
            if self.debug {
                trace("unset:    ", name);
            }
            vars.retain(|(key, _)| key != name);
        }
        for record in assignments {
            if self.debug {
                trace("setenv:   ", record);
            }
            assign(&mut vars, record.as_bytes());
        }
        Ok(vars)
    }

    fn run(&self, args: &[OsString]) -> ExitCode {
        let count = args
            .iter()
            .take_while(|s| s.as_bytes().contains(&b'='))
            .count();
        let (assignments, command) = args.split_at(count);
        let vars = match self.environment(assignments) {
            Ok(vars) => vars,
            Err(e) => return DIAG.error(e, INTERNAL_ERROR),
        };
        let Some((program, rest)) = command.split_first() else {
            if self.directory.is_some() {
                return DIAG.usage("must specify command with --chdir (-C)", INTERNAL_ERROR);
            }
            if self.argv0.is_some() {
                return DIAG.usage("must specify command with --argv0 (-a)", INTERNAL_ERROR);
            }
            let result = bu_io::stdout(|out| {
                for (name, value) in vars {
                    out.write_all(name.as_bytes())?;
                    if let Some(value) = value {
                        out.write_all(b"=")?;
                        out.write_all(value.as_bytes())?;
                    }
                    out.write_all(&[if self.null { 0 } else { b'\n' }])?;
                }
                Ok(())
            });
            return match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => DIAG.error(e, INTERNAL_ERROR),
            };
        };
        if self.null {
            return DIAG.usage("cannot specify --null (-0) with command", INTERNAL_ERROR);
        }
        if let Some(dir) = &self.directory {
            if self.debug {
                trace("chdir:    ", dir);
            }
            if let Err(e) = env::set_current_dir(dir) {
                return DIAG.error(
                    format!("cannot change directory to {}: {}", locale(dir), reason(e)),
                    INTERNAL_ERROR,
                );
            }
        }
        let arg0 = self.argv0.as_ref().unwrap_or(program);
        if self.debug {
            trace("executing: ", program);
            for (i, arg) in std::iter::once(arg0).chain(rest).enumerate() {
                eprintln!("   arg[{i}]= {}", locale(arg));
            }
        }
        if let Err(e) = self.signals.apply() {
            return DIAG.error(e, INTERNAL_ERROR);
        }
        let error = bu_sys::preserve_sigpipe(&mut Command::new(program))
            .arg0(arg0)
            .args(rest)
            .env_clear()
            .envs(vars.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))))
            .exec();
        let status = if error.kind() == io::ErrorKind::NotFound {
            NOT_FOUND
        } else {
            CANNOT_EXECUTE
        };
        DIAG.error(format!("{}: {}", locale(program), reason(error)), status)
    }
}

// Use bu-diag's short errno text; Breenix libc's own sentences differ.
fn reason(error: io::Error) -> String {
    let text = bu_diag::file_error(&error);
    text.split(" (os error ").next().unwrap_or(&text).to_owned()
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let mut settings = Settings::default();
    let mut args: Vec<_> = argv.skip(1).collect();
    let mut expansions = 0;
    let mut pos = 0;
    while let Some(word) = args.get(pos) {
        if word == "--" {
            pos += 1;
            break;
        }
        if !word.as_bytes().starts_with(b"-") || word == "-" {
            break;
        }
        // Parse one option cluster at a time. A split string can insert
        // a command before the next option, making it a command argument.
        let mut group = vec![word.clone()];
        if pos + 1 < args.len() {
            group.push(OsString::new());
        }
        let parsed = match bu_opt::parse(OPTIONS, &group, true) {
            Ok(parsed) => parsed,
            Err(e) => return DIAG.usage(e, INTERNAL_ERROR),
        };
        let consumed = group.len() - parsed.operands.len();
        pos += consumed;
        for option in parsed.options {
            // If the parser consumed the second word, it is the separate
            // argument of the final (value-taking) option in this cluster.
            let value = if consumed == 2 && option.value.is_some() {
                Some(args[pos - 1].as_os_str())
            } else {
                option.value
            };
            let arg = value.unwrap_or_default();
            match option.name {
                "help" => return DIAG.help(HELP, 0),
                "version" => return DIAG.version(env!("CARGO_PKG_VERSION"), 0),
                "ignore-environment" => settings.clear = true,
                "null" => settings.null = true,
                "debug" => settings.debug = true,
                "unset" => settings.unset.push(arg.into()),
                "env0-from" => settings.files.push(arg.into()),
                "argv0" => settings.argv0 = Some(arg.into()),
                "chdir" => settings.directory = Some(arg.into()),
                "list-signal-handling" => settings.signals.list = true,
                "split-string" => {
                    expansions += 1;
                    if expansions > 256 {
                        return DIAG.error("too many -S expansions", INTERNAL_ERROR);
                    }
                    let words = match split::words(arg) {
                        Ok(words) => words,
                        Err(e) => return DIAG.error(e, INTERNAL_ERROR),
                    };
                    if settings.debug {
                        eprintln!("split -S: {}", locale(arg));
                        for (i, word) in words.iter().enumerate() {
                            let prefix = if i == 0 { " into:    " } else { "     &    " };
                            eprintln!("{prefix}{}", locale(word));
                        }
                    }
                    args.splice(pos..pos, words);
                }
                name => {
                    if arg.to_str().is_none() {
                        return DIAG
                            .usage(format!("{}: invalid signal", locale(arg)), INTERNAL_ERROR);
                    }
                    if let Err(e) = settings
                        .signals
                        .change(name, value.and_then(std::ffi::OsStr::to_str))
                    {
                        return DIAG.usage(e, INTERNAL_ERROR);
                    }
                }
            }
        }
    }
    if args.get(pos).is_some_and(|s| s == "-") {
        settings.clear = true;
        pos += 1;
    }
    settings.run(&args[pos..])
}
