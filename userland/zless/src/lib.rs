//! gzip zless(1) and zmore(1), and the pagers of bzip2 and XZ Utils
//! (`helpers`). The less preprocessor receives the name as a quoted
//! positional parameter, never as part of a shell command.
#![forbid(unsafe_code)]
mod helpers;

use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    process::{Command, ExitCode, Stdio},
};

/// The command in PAGER, split at white space. No shell is started.
fn pager(default: &str) -> Command {
    let value = env::var_os("PAGER").unwrap_or_default();
    let mut words = value
        .as_bytes()
        .split(u8::is_ascii_whitespace)
        .filter(|word| !word.is_empty())
        .map(OsStr::from_bytes);
    let mut cmd = Command::new(words.next().unwrap_or(OsStr::new(default)));
    cmd.args(words);
    cmd
}

fn page(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> io::Result<u8> {
    if !matches!(name, "zless" | "zmore") {
        return helpers::page(name, version, argv.skip(1).collect());
    }
    let more = name == "zmore";
    let mut args = argv.skip(1).peekable();
    if let Some(arg) = args.peek() {
        if arg == "--help" {
            if more {
                bu_diag::stdout(|out| {
                    writeln!(out, "Usage: zmore [--] [FILE]...\nPage plain or compressed text. Set PAGER to supply pager options.")
                })?;
            } else {
                bu_diag::stdout(|out| {
                    writeln!(out, "Usage: {name} [OPTION]... [FILE]...\nPage plain or compressed text. Put pager options before file names.\nUse -- before a name beginning with a dash.")
                })?;
            }
            return Ok(0);
        }
        if arg == "--version" {
            bu_diag::stdout(|out| writeln!(out, "{}", bu_diag::version_line(name, version)))?;
            return Ok(0);
        }
        if more && arg == "--" {
            args.next();
        } else if more && arg != "-" && arg.as_bytes().starts_with(b"-") {
            io::stderr().write_all(
                &[
                    b"zmore: ".as_slice(),
                    arg.as_bytes(),
                    b": unknown option; try '/usr/bin/zmore --help' for help\n",
                ]
                .concat(),
            )?;
            return Ok(1);
        }
    }
    let mut cmd = if more {
        pager("more")
    } else {
        Command::new("less")
    };
    cmd.env("LESSOPEN", "|gzip -cdfq -- %s");
    if !more {
        cmd.env("LESSMETACHARS", " \t\n;*?\"()<>[|&^\x60#\\$%=~");
        return Err(cmd.args(args).exec());
    }

    // Breenix more, like more(1), does not run LESSOPEN. Feed its stdin
    // directly so the installed pager works without changing ordinary more.
    let mut files: Vec<_> = args.collect();
    if files.is_empty() {
        files.push("-".into());
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let mut stream = child.stdin.take().unwrap();
    let mut failed = false;
    for file in &files {
        if files.len() > 1 {
            // zmore 1.13, suite case many.
            let rule = b"::::::::::::::\n";
            if let Err(e) =
                stream.write_all(&[rule.as_slice(), file.as_bytes(), b"\n", rule].concat())
            {
                failed |= e.kind() != io::ErrorKind::BrokenPipe;
                break;
            }
        }
        if let Err(e) = gzip::page(file, &mut stream) {
            if e.kind() == io::ErrorKind::BrokenPipe {
                break;
            }
            failed = true;
        }
    }
    drop(stream);
    let status = child.wait()?;
    Ok(if failed {
        1
    } else {
        status.code().unwrap_or(1) as u8
    })
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("zless", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    match page(name, version, argv) {
        Ok(code) => code.into(),
        Err(e) => bu_diag::Diagnostics(name).error(e, bu_diag::FAILURE),
    }
}
