#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_fmt::escape::{expand, Mode};
use bu_opt::Info;
use std::{env, io::Write, os::unix::ffi::OsStrExt, process::ExitCode};

const HELP: &str = "Usage: echo [-neE]... [WORD]...\n\
Separate words with spaces. Use -n to omit the final newline.\n\
-e expands backslash escapes (including \\c to stop), -E leaves them literal.\n\
Use --help or --version alone to show help or version information.\n";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("echo");
    if let Err(err) = bu_sys::default_sigpipe() {
        return diag.error(err, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let posix = env::var_os("POSIXLY_CORRECT").is_some();
    if !posix {
        match bu_opt::information(args.iter().cloned()) {
            Some(Info::Help) => return diag.help(HELP, 0),
            Some(Info::Version) => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            None => {}
        }
    }
    let mut words = args.into_iter().peekable();
    let mut newline = true;
    let mut escape = posix;
    // Unknown options (including --) are data. Validate the entire group
    // before acting on any letter. POSIX mode only starts parsing on -n.
    if !posix || words.peek().is_some_and(|s| s == "-n") {
        while let Some(word) = words.peek() {
            let Some(flags) = word.as_bytes().strip_prefix(b"-") else {
                break;
            };
            if flags.is_empty() || !flags.iter().all(|b| b"neE".contains(b)) {
                break;
            }
            for flag in flags {
                match flag {
                    b'n' => newline = false,
                    b'e' => escape = true,
                    _ => escape = posix,
                }
            }
            words.next();
        }
    }
    diag.finish(
        bu_io::stdout(|out| {
            for (i, word) in words.enumerate() {
                if i > 0 {
                    out.write_all(b" ")?
                }
                if escape {
                    if !expand(out, word.as_bytes(), Mode::Echo)? {
                        return Ok(());
                    }
                } else {
                    out.write_all(word.as_bytes())?
                }
            }
            if newline {
                out.write_all(b"\n")?
            }
            Ok(())
        }),
        0,
    )
}
