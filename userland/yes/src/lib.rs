#![forbid(unsafe_code)]
use std::env;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const DEFAULT_WORD: &[u8] = b"y";
const BLOCK_SIZE: usize = 8192;
const HELP: &str = "\
Usage: yes [STRING]...
Repeat the STRINGs as one line. With no STRING, repeat y.
  --help     Show this help and exit
  --version  Show the version and exit
  --         End option processing
";

fn write_output(
    argv: impl Iterator<Item = std::ffi::OsString>,
    mut stdout: impl Write,
) -> io::Result<bool> {
    let stop_at_operand = env::var_os("POSIXLY_CORRECT").is_some();
    let mut options = true;
    let mut have_operand = false;
    let mut line = Vec::new();
    for argument in argv.skip(1) {
        let bytes = argument.as_bytes();
        if options && bytes.starts_with(b"-") && bytes.len() > 1 {
            match bytes {
                b"--" => {
                    options = false;
                    continue;
                }
                prefix if b"--help".starts_with(prefix) => {
                    return stdout.write_all(HELP.as_bytes()).map(|()| true);
                }
                prefix if b"--version".starts_with(prefix) => {
                    return writeln!(
                        stdout,
                        "{}",
                        bu_diag::version_line("yes", env!("CARGO_PKG_VERSION"))
                    )
                    .map(|()| true);
                }
                _ => {
                    let (reason, word) = if bytes.starts_with(b"--") {
                        (b"yes: unrecognized option '".as_slice(), bytes)
                    } else {
                        (b"yes: invalid option -- '".as_slice(), &bytes[1..2])
                    };
                    let _ = io::stderr().lock().write_all(
                        &[reason, word, b"'\nTry 'yes --help' for more information.\n"].concat(),
                    );
                    return Ok(false);
                }
            }
        }
        if have_operand {
            line.push(b' ');
        }
        line.extend_from_slice(bytes);
        have_operand = true;
        if stop_at_operand {
            options = false;
        }
    }
    if !have_operand {
        line.extend_from_slice(DEFAULT_WORD);
    }
    line.push(b'\n');

    // Assemble whole lines once so each write can carry many repetitions.
    let repeats = (BLOCK_SIZE / line.len()).max(1);
    let block = line.repeat(repeats);
    loop {
        stdout.write_all(&block)?;
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    match bu_sys::default_sigpipe().and_then(|()| write_output(argv, bu_sys::Stdout)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        // Keep the command's descriptor diagnostic independent of host strerror.
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
        Err(e) if e.raw_os_error() == Some(bu_sys::errno::EBADF) => bu_sys::finish(
            "yes",
            Err(io::Error::other(format!(
                "The file descriptor is invalid (os error {})",
                bu_sys::errno::EBADF
            ))),
        ),
        Err(e) => bu_sys::finish("yes", Err(e)),
    }
}
