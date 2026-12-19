//! factor(1) — print prime factors.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: factor [OPTION] [NUMBER]...
Read decimal integers from arguments or from whitespace-separated input.
Each result starts with the number and lists its factors in increasing order.
  -h, --exponents  Group repeated factors as powers.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("exponents", Some('h'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("factor");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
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

    let powers = !parsed.options.is_empty();
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        let mut print = |token: &[u8]| -> io::Result<()> {
            let digits = token.strip_prefix(b"+").unwrap_or(token);
            let number = std::str::from_utf8(digits)
                .ok()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<bu_num::Number>().ok());
            let Some(n) = number else {
                failed = true;
                diag.error(
                    format_args!(
                        "{} is not a valid positive integer",
                        bu_quote::locale(OsStr::from_bytes(token))
                    ),
                    1,
                );
                return Ok(());
            };
            let factors = n
                .factors()
                .map_err(|_| io::Error::other("invalid integer"))?;
            write!(out, "{n}:")?;
            for group in factors.chunk_by(|a, b| powers && a == b) {
                write!(out, " {}", group[0])?;
                if group.len() > 1 {
                    write!(out, "^{}", group.len())?;
                }
            }
            writeln!(out)
        };
        if parsed.operands.is_empty() {
            let mut input = bu_io::stdin()?;
            let mut token = Vec::new();
            loop {
                let buf = input.fill_buf()?;
                if buf.is_empty() {
                    if !token.is_empty() {
                        print(&token)?;
                    }
                    break;
                }
                for &byte in buf {
                    if !byte.is_ascii_whitespace() {
                        token.push(byte);
                    } else if !token.is_empty() {
                        print(&token)?;
                        token.clear();
                    }
                }
                let used = buf.len();
                input.consume(used);
            }
        } else {
            for n in parsed.operands {
                print(n.as_bytes())?;
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    ffi::OsStr,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};
