//! pwdx(1), proc_pid_cwd(5). Keep symlink contents as bytes.
use bu_proc::Proc;
use std::{
    fs,
    io::{self, Write},
};
fn run(p: &Proc, args: &[&[u8]], out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut status = 0;
    let mut operands = false;
    let mut any = false;
    for &arg in args {
        if !operands {
            match arg {
                b"--" => {
                    operands = true;
                    continue;
                }
                b"--help" | b"-h" => {
                    bu_diag::stdout(|out| {
                        writeln!(
                            out,
                            "Usage: pwdx PID...\nPrint the working directory of each process."
                        )
                    })?;
                    return Ok(0);
                }
                b"--version" | b"-V" => {
                    bu_diag::stdout(|out| {
                        writeln!(
                            out,
                            "{}",
                            bu_diag::version_line("pwdx", env!("CARGO_PKG_VERSION"))
                        )
                    })?;
                    return Ok(0);
                }
                _ => (),
            }
        }
        any = true;
        let raw = arg.strip_prefix(b"/proc/").unwrap_or(arg);
        let Some(pid) = std::str::from_utf8(raw)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|_| raw.iter().all(u8::is_ascii_digit))
        else {
            err.write_all(b"pwdx: invalid process id: ")?;
            err.write_all(arg)?;
            writeln!(err)?;
            return Ok(1);
        };
        match fs::read_link(p.process(pid).join("cwd")) {
            Ok(path) => {
                write!(out, "{pid}: ")?;
                out.write_all(path.as_os_str().as_encoded_bytes())?;
                writeln!(out)?
            }
            Err(e) => {
                status = 1;
                match e.kind() {
                    io::ErrorKind::NotFound => writeln!(err, "{pid}: No such process")?,
                    io::ErrorKind::PermissionDenied => writeln!(err, "{pid}: Permission denied")?,
                    _ => writeln!(err, "{pid}: {e}")?,
                }
            }
        }
    }
    if !any {
        return Err(io::Error::other("expected a process ID"));
    }
    Ok(status)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("pwdx: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let args = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>();
    let mut err = io::stderr().lock();
    match run(&Proc::new("/"), &args, &mut io::stdout().lock(), &mut err) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = writeln!(err, "pwdx: {e}");
            1.into()
        }
    }
}
#[cfg(test)]
mod tests;
