#![forbid(unsafe_code)]
mod variables;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_sys::configuration;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
use variables::VARIABLES;

const HELP: &str = "Usage: getconf [-v SPEC] NAME [PATH]
       getconf -a [PATH]
Read configuration values from the running system.
  -a, --all       List values, using / as the default filesystem path
  -v SPEC         Select POSIX_V7_LP64_OFF64 or POSIX_V8_LP64_OFF64
  --help          Print usage
  --version       Print the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("specification", Some('v'), Arg::Required),
    Spec::new("version", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
];
#[derive(Clone, Copy)]
enum Query {
    System(i32),
    Path(i32),
    StringValue(i32),
    Limit(i128),
}
impl Query {
    fn value(self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        let n = match self {
            Self::System(key) => configuration::system(key)?,
            Self::Path(key) => configuration::path(key, path)?,
            Self::StringValue(key) => return configuration::string(key).map(|s| s.map(|v| v.0)),
            Self::Limit(n) => return Ok(Some(n.to_string().into_bytes())),
        };
        Ok(n.map(|n| n.to_string().into_bytes()))
    }
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("getconf");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    let mut all = false;
    for opt in parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "all" => all = true,
            _ => {
                let spec = opt.value.unwrap().as_encoded_bytes();
                if !matches!(spec, b"POSIX_V7_LP64_OFF64" | b"POSIX_V8_LP64_OFF64") {
                    let _ = io::stderr().lock().write_all(
                        &[
                            b"getconf: unsupported specification: ".as_slice(),
                            spec,
                            b"\n",
                        ]
                        .concat(),
                    );
                    return 1.into();
                }
            }
        }
    }
    let mut operands = parsed.operands.into_iter();
    let selected = if all {
        VARIABLES
    } else {
        let Some(name) = operands.next() else {
            return diag.usage("missing variable", 2);
        };
        let Some(entry) = VARIABLES.iter().find(|(key, _)| name == *key) else {
            let _ = io::stderr().lock().write_all(
                &[
                    b"getconf: Unrecognized variable \x60".as_slice(),
                    name.as_encoded_bytes(),
                    b"'\n",
                ]
                .concat(),
            );
            return 2.into();
        };
        if matches!(entry.1, Query::Path(_)) != (operands.len() == 1) {
            return diag.usage("path variables require exactly one pathname", 2);
        }
        std::slice::from_ref(entry)
    };
    let path = operands.next().map(Path::new).unwrap_or(Path::new("/"));
    if operands.next().is_some() {
        return diag.usage("too many arguments", 2);
    }
    let mut status = 0;
    let result = bu_io::stdout(|out| {
        for &(name, query) in selected {
            let value = match query.value(path) {
                Ok(value) => value,
                Err(e) => {
                    if !all && matches!(query, Query::Path(_)) {
                        let _ = io::stderr().lock().write_all(
                            &[
                                b"getconf: pathconf: ".as_slice(),
                                path.as_os_str().as_encoded_bytes(),
                                b": ",
                                bu_diag::file_error(&e).as_bytes(),
                                b"\n",
                            ]
                            .concat(),
                        );
                        status = 3;
                        break;
                    }
                    diag.error(format!("{name}: {}", bu_diag::file_error(&e)), 1);
                    status = 1;
                    if !all {
                        break;
                    }
                    None
                }
            };
            if all {
                write!(out, "{name:<35}")?
            }
            out.write_all(
                value
                    .as_deref()
                    .unwrap_or(if all { b"" } else { b"undefined" }),
            )?;
            writeln!(out)?;
        }
        Ok(())
    });
    diag.finish(result, status)
}
