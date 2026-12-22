//! accton(8): turn process accounting on or off with acct(2) (Breenix K55).
//! The kernel appends an acct(5) record to the file as each process ends.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "accton";
/// The file `on` names, where the GNU accounting utilities look by default.
pub const DEFAULT_FILE: &str = "/var/log/account/pacct";
const USAGE: &str = "Usage: accton [OPTION] on|off|ACCOUNTING_FILE";

fn help() -> String {
    format!(
        "{USAGE}
Turn process accounting on or off, or switch it to another file.

  on               turn accounting on, writing to the default file
  off              turn accounting off
  ACCOUNTING_FILE  turn accounting on, writing to this file, which must exist
  -h, --help       show this help and exit
  -V, --version    show the version and exit

The default accounting file is '{DEFAULT_FILE}'.
Changing accounting needs privilege. The exit status is the system error
number when the kernel refuses.
"
    )
}

/// The kernel's accounting switch.
pub trait Accounting {
    fn set(&mut self, file: Option<&Path>) -> io::Result<()>;
}

struct Kernel;
impl Accounting for Kernel {
    fn set(&mut self, file: Option<&Path>) -> io::Result<()> {
        bu_sys::procctl::accounting(file)
    }
}

/// The reference writes its usage complaints to standard output.
fn usage(out: &mut dyn Write, reason: Option<&str>) -> u8 {
    if let Some(reason) = reason {
        let _ = writeln!(out, "{NAME}: {reason}");
    }
    let _ = writeln!(out, "{USAGE}\nTry '{NAME} --help' for more information.");
    1
}

pub fn run(args: &[OsString], kernel: &mut dyn Accounting, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    if let Some(option) = parsed.options.first() {
        if option.name == "help" {
            let _ = out.write_all(help().as_bytes());
        } else {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
        }
        return 0;
    }
    if let Err(reason) = result {
        let _ = writeln!(err, "{NAME}: {}", reason.to_string_lossy());
        return usage(out, None);
    }
    let file = match parsed.operands.as_slice() {
        [] => return usage(out, Some("no arguments")),
        [one] => one,
        _ => return usage(out, Some("too many arguments")),
    };
    let target: Option<PathBuf> = match file.as_encoded_bytes() {
        word if word.eq_ignore_ascii_case(b"off") => {
            let _ = writeln!(out, "Turning off process accounting.");
            None
        }
        word if word.eq_ignore_ascii_case(b"on") => {
            let _ = writeln!(
                out,
                "Turning on process accounting, file set to the default '{DEFAULT_FILE}'."
            );
            Some(DEFAULT_FILE.into())
        }
        _ => {
            let _ = writeln!(
                out,
                "Turning on process accounting, file set to '{}'.",
                file.to_string_lossy()
            );
            Some(PathBuf::from(file))
        }
    };
    let _ = out.flush();
    match kernel.set(target.as_deref()) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: {}", bu_diag::file_error(&e));
            // The exit status is the error number, as the reference's is.
            e.raw_os_error()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|&n| n != 0)
                .unwrap_or(1)
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Kernel, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
