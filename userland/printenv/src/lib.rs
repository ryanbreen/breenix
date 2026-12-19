#![forbid(unsafe_code)]
use bu_diag::{Diagnostics, TROUBLE};
use bu_opt::{Arg, Spec};
use std::env;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const HELP: &str = "Usage: printenv [OPTION]... [NAME]...
Write the requested values in order, or every NAME=VALUE pair if no names are given.
  -0, --null   Terminate each record with a zero byte
      --help   Show this summary
      --version  Show the program version
";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("printenv");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, TROUBLE);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let options = [
        Spec::new("null", Some('0'), Arg::Flag),
        Spec::new("help", None, Arg::Flag),
        Spec::new("version", None, Arg::Flag),
    ];
    let parsed = match bu_opt::parse(&options, &args, true) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, TROUBLE),
    };
    let mut end = b'\n';
    for option in parsed.options {
        match option.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => end = 0,
        }
    }
    let mut status = 0;
    let result = bu_io::stdout(|out| {
        if parsed.operands.is_empty() {
            for (key, value) in env::vars_os() {
                out.write_all(key.as_bytes())?;
                out.write_all(b"=")?;
                out.write_all(value.as_bytes())?;
                out.write_all(&[end])?;
            }
        } else {
            for name in parsed.operands {
                match env::var_os(name) {
                    Some(value) => {
                        out.write_all(value.as_bytes())?;
                        out.write_all(&[end])?;
                    }
                    None => status = 1,
                }
            }
        }
        Ok(())
    });
    match result {
        Ok(()) => status.into(),
        Err(e) => diag.error(e, TROUBLE),
    }
}
