#![forbid(unsafe_code)]
mod command;
use bu_proc::Proc;
use bu_sys::signal::SIGKILL;
use std::io::{self, Write};

fn run(
    p: &Proc,
    args: &[&[u8]],
    out: &mut dyn Write,
    err: &mut dyn Write,
    mut signal: impl FnMut(i32, i32) -> io::Result<()>,
) -> io::Result<u8> {
    command::run(p, args, out, err, |pid| signal(pid, SIGKILL))
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("fuser: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let args = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>();
    let mut err = io::stderr().lock();
    match run(
        &Proc::new("/"),
        &args,
        &mut io::stdout().lock(),
        &mut err,
        bu_sys::process::kill,
    ) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = writeln!(err, "fuser: {e}");
            1.into()
        }
    }
}
#[cfg(test)]
mod tests;
