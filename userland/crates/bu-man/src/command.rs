//! Options and diagnostics common to these tools. Each takes --help, --usage,
//! and --version, and points at the first two after a usage error.
use bu_diag::Diagnostics;
use bu_opt::{Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

pub struct Command {
    pub name: &'static str,
    pub version: &'static str,
    /// The synopsis, as --help and a wrong number of operands print it.
    pub synopsis: &'static str,
    /// The rest of --help.
    pub help: &'static str,
    pub options: &'static [Spec],
}

/// `NAME: message`, with the message's bytes as given.
pub fn report(name: &str, message: &[u8]) {
    let _ = io::stderr().write_all(&[name.as_bytes(), b": ", message, b"\n"].concat());
}

/// A message built from text and names that need not be UTF-8.
pub fn message(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

impl Command {
    /// The options and operands, or the status of a finished command: --help,
    /// --usage, and --version answer even when a later word is wrong.
    pub fn parse<'a>(&self, args: &'a [OsString]) -> Result<Parsed<'a>, ExitCode> {
        let diag = Diagnostics(self.name);
        let (parsed, result) = bu_opt::getopt_partial(self.options, args);
        for option in &parsed.options {
            match option.name {
                "help" => {
                    return Err(diag.help(&format!("Usage: {}\n\n{}", self.synopsis, self.help), 0))
                }
                "usage" => return Err(diag.help(&format!("Usage: {}\n", self.synopsis), 0)),
                "version" => return Err(diag.version(self.version, 0)),
                _ => (),
            }
        }
        result.map_err(|e| self.usage(&e))?;
        Ok(parsed)
    }

    /// `NAME: reason` and where to read more, with status 1.
    pub fn usage(&self, reason: impl AsRef<OsStr>) -> ExitCode {
        report(self.name, reason.as_ref().as_bytes());
        self.pointer()
    }

    /// The synopsis and where to read more, for a wrong number of operands.
    pub fn operands(&self) -> ExitCode {
        let _ = writeln!(io::stderr(), "Usage: {}", self.synopsis);
        self.pointer()
    }

    fn pointer(&self) -> ExitCode {
        let _ = writeln!(
            io::stderr(),
            "Try '{0} --help' or '{0} --usage' for more information.",
            self.name
        );
        ExitCode::FAILURE
    }
}

/// The last value given for an option, and whether an option was given.
pub trait Values<'a> {
    fn last(&self, name: &str) -> Option<&'a OsStr>;
    fn has(&self, name: &str) -> bool;
}

impl<'a> Values<'a> for Parsed<'a> {
    fn last(&self, name: &str) -> Option<&'a OsStr> {
        self.options.iter().rfind(|o| o.name == name)?.value
    }
    fn has(&self, name: &str) -> bool {
        self.options.iter().any(|o| o.name == name)
    }
}
