//! The command line of the console tools whose usage errors exit 64 with the
//! help on standard error: -h and -V act as they are met, before a later
//! error on the line, and a console that cannot be reached is reported in the
//! lookup's own words.
use crate::{keyboard, Console};
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
};

/// sysexits(3)'s EX_USAGE.
const USAGE: u8 = 64;

pub const HELP: Spec = Spec::new("help", Some('h'), Arg::Flag);
pub const VERSION: Spec = Spec::new("version", Some('V'), Arg::Flag);
pub const CONSOLE: Spec = Spec::new("console", Some('C'), Arg::Required);

pub struct Front {
    pub name: &'static str,
    pub version: &'static str,
    pub help: &'static str,
}

impl Front {
    /// Read the command line, which excludes the command's name. An error is
    /// the status to exit with: the help or the version was printed, or the
    /// line was refused.
    pub fn options<'a>(
        &self,
        table: &[Spec],
        args: &'a [OsString],
    ) -> Result<Parsed<'a>, ExitCode> {
        let (parsed, result) = bu_opt::getopt_partial(table, args);
        for option in &parsed.options {
            match option.name {
                "help" => {
                    return Err(self.printed(bu_diag::stdout(|out| writeln!(out, "{}", self.help))))
                }
                "version" => {
                    return Err(self.printed(bu_diag::print_version(self.name, self.version)))
                }
                _ => {}
            }
        }
        match result {
            Ok(()) => Ok(parsed),
            Err(message) => {
                let mut err = io::stderr().lock();
                let _ = write!(err, "{}: ", self.name);
                let _ = err.write_all(message.as_encoded_bytes());
                let _ = writeln!(err);
                drop(err);
                Err(self.usage())
            }
        }
    }

    /// Print the help on standard error, for a line that asks for nothing the
    /// command does.
    pub fn usage(&self) -> ExitCode {
        let _ = writeln!(io::stderr(), "{}", self.help);
        ExitCode::from(USAGE)
    }

    /// The console to act on (see [`keyboard`]).
    pub fn console(&self, device: Option<&OsStr>) -> Result<Console, ExitCode> {
        keyboard(device).map_err(|e| {
            let _ = writeln!(io::stderr(), "{e}");
            ExitCode::FAILURE
        })
    }

    /// Report an error and give the status to exit with.
    pub fn error(&self, message: impl std::fmt::Display, status: u8) -> ExitCode {
        let _ = writeln!(io::stderr(), "{}: {message}", self.name);
        ExitCode::from(status)
    }

    /// The status of having written to standard output.
    pub fn printed(&self, result: io::Result<()>) -> ExitCode {
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => self.error(bu_diag::file_error(&e), 1),
        }
    }
}

/// The value of the last use of an option.
pub fn last<'a>(parsed: &Parsed<'a>, name: &str) -> Option<&'a OsStr> {
    let mut uses = parsed.options.iter().rev();
    uses.find(|option| option.name == name)
        .and_then(|option| option.value)
}
