#![forbid(unsafe_code)]
use bu_opt::{Arg::Flag, Spec};
use std::{
    ffi::OsString,
    fs::{File, Permissions},
    io::{self, IsTerminal, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    process::ExitCode,
};
fn terminal() -> io::Result<Option<File>> {
    let (input, output, error) = (io::stdin(), io::stdout(), io::stderr());
    for fd in [input.as_fd(), output.as_fd(), error.as_fd()] {
        if fd.is_terminal() {
            return fd.try_clone_to_owned().map(File::from).map(Some);
        }
    }
    Ok(None)
}
/// A refused option: the parser's message and the pointer to --help, status 1.
struct Usage(OsString);
fn run(args: &[OsString]) -> io::Result<Result<u8, Usage>> {
    let p = match bu_opt::getopt_native(
        &[
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
            Spec::new("verbose", Some('v'), Flag),
        ],
        args,
    ) {
        Ok(p) => p,
        Err(e) => return Ok(Err(Usage(e))),
    };
    let mut verbose = false;
    for o in p.options {
        match o.name {
            "help" => {
                writeln!(io::stdout(),"Usage: mesg [-v] [y|n]\nAllow (y), block (n), or query messages on this terminal.\n  -v, --verbose   Report the resulting setting")?;
                return Ok(Ok(0));
            }
            "version" => {
                writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("mesg", env!("CARGO_PKG_VERSION"))
                )?;
                return Ok(Ok(0));
            }
            _ => verbose = true,
        }
    }
    let Some(file) = terminal()? else {
        if verbose {
            writeln!(io::stderr(), "mesg: no tty")?;
        }
        return Ok(Ok(2));
    };
    let mode = file.metadata()?.permissions().mode();
    let enabled = match p.operands.as_slice() {
        [] => mode & 0o020 != 0,
        [arg] => {
            let yes = match arg.as_encoded_bytes() {
                b"y" => true,
                b"n" => false,
                other => {
                    let text = [b"invalid argument: ".as_slice(), other].concat();
                    return Ok(Err(Usage(std::ffi::OsStr::from_bytes(&text).to_owned())));
                }
            };
            file.set_permissions(Permissions::from_mode(if yes {
                mode | 0o020
            } else {
                mode & !0o022
            }))?;
            yes
        }
        _ => return Err(io::Error::other("too many arguments")),
    };
    if p.operands.is_empty() || verbose {
        writeln!(io::stdout(), "is {}", if enabled { "y" } else { "n" })?;
    }
    Ok(Ok(u8::from(!enabled)))
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(Ok(status)) => status.into(),
        Ok(Err(Usage(message))) => {
            let text = [
                b"mesg: ".as_slice(),
                message.as_bytes(),
                b"\nTry 'mesg --help' for more information.\n",
            ]
            .concat();
            let _ = io::stderr().lock().write_all(&text);
            ExitCode::FAILURE
        }
        Err(e) => bu_diag::Diagnostics("mesg").error(e, 2),
    }
}
