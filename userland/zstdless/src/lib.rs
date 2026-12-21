//! zstdless(1). Pass the decoded stream to less without shell expansion.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, Stdio},
};
fn page(args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let mut cmd = Command::new("less");
    let mut files = Vec::new();
    let mut options = true;
    for arg in args.skip(1) {
        if options && arg == "--" {
            options = false
        } else if options && arg != "-" && arg.as_bytes().starts_with(b"-") {
            if arg == "--help" {
                writeln!(io::stdout(),"Usage: zstdless [LESS-OPTION ...] [--] [FILE ...]\nRead Zstandard data through less.")?;
                return Ok(0);
            }
            if arg == "--version" {
                writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("zstdless", env!("CARGO_PKG_VERSION"))
                )?;
                return Ok(0);
            }
            cmd.arg(arg);
        } else {
            files.push(arg)
        }
    }
    if files.is_empty() {
        files.push("-".into())
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    let result = files.iter().try_for_each(|f| bu_zstd::filter(f, &mut pipe));
    drop(pipe);
    let status = child.wait()?;
    if let Err(e) = result {
        if e.kind() != io::ErrorKind::BrokenPipe {
            return Err(e);
        }
    }
    Ok(status.code().unwrap_or(1) as u8)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match page(argv) {
        Ok(s) => s.into(),
        Err(e) => {
            eprintln!("zstdless: {e}");
            ExitCode::FAILURE
        }
    }
}
