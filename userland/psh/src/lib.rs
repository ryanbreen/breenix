//! psh, the POSIX shell, following POSIX.1-2024 XCU chapter 2 and sh(1p).
//! Messages and unspecified details follow `bash --posix`, observed as a
//! black box.
#![forbid(unsafe_code)]
use bu_diag::{file_error, Diagnostics, CANNOT_EXECUTE, NOT_FOUND, TROUBLE};
use bu_sys::signal::{self, sigaction, Sigaction};
use input::Input;
use options::Parsed;
use shell::{Opt, Shell};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    process::ExitCode,
};

mod arith;
mod ast;
mod builtins;
mod directory;
mod exec;
mod expand;
mod input;
mod options;
mod parser;
mod pattern;
mod quote;
mod redirect;
mod shell;
mod umask;

const HELP: &str = "\
Usage: psh [OPTION]... [SCRIPT [ARG]...]
       psh [OPTION]... -c COMMANDS [NAME [ARG]...]
       psh [OPTION]... -s [ARG]...
Run shell commands from a script, a string, or standard input.

  -c  Read the commands from the first operand; NAME becomes $0
  -i  Prompt for commands, as on a terminal
  -s  Read standard input, and use the operands as $1, $2, ...

Settings, which set can also change. A plus sign turns one off:
  -a  Export each variable that is assigned
  -b  Report a background job as soon as it ends
  -C  Keep > from replacing a regular file (>| still does)
  -e  Exit when a command fails
  -f  Do not expand pathname patterns
  -h  Remember where commands are
  -n  Check the syntax without running commands
  -u  Treat an unset parameter as an error
  -v  Show the input as it is read
  -x  Show each command before it runs
  -o NAME  Set an option by name: allexport, errexit, hashall, ignoreeof,
      noclobber, noexec, noglob, nolog, notify, nounset, pipefail,
      verbose, or xtrace. Alone, list the settings

  --help     Show this guide
  --version  Show the version
";

/// Let the keyboard's signals reach the commands but not the shell.
fn ignore_keyboard() -> io::Result<()> {
    for number in [signal::SIGINT, signal::SIGQUIT] {
        sigaction(number, Some(&Sigaction::ignore()), None)?;
    }
    Ok(())
}

/// What an interactive shell ignores: a plain `kill` too.
fn ignore_signals() -> io::Result<()> {
    ignore_keyboard()?;
    sigaction(signal::SIGTERM, Some(&Sigaction::ignore()), None)
}

/// The actions an interactive shell started with, which its commands get.
#[derive(Default)]
pub struct Inherited(Vec<(i32, Sigaction)>);

impl Inherited {
    fn save() -> io::Result<Self> {
        let mut actions = Vec::new();
        for number in [signal::SIGINT, signal::SIGQUIT, signal::SIGTERM] {
            let mut action = Sigaction::default_action();
            sigaction(number, None, Some(&mut action))?;
            actions.push((number, action));
        }
        Ok(Self(actions))
    }

    pub fn restore(&self) {
        for (number, action) in &self.0 {
            // The system accepted the same action before.
            let _ = sigaction(*number, Some(action), None);
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    // A script can close or reuse any descriptor, also an inherited one.
    bu_sys::shell::close_missing_stdio();
    if let Err(error) = bu_sys::default_sigchld() {
        return Diagnostics("psh").error(error, TROUBLE);
    }
    let mut words: Vec<_> = argv.map(OsString::into_vec).collect();
    let name = if words.is_empty() {
        b"psh".to_vec()
    } else {
        words.remove(0)
    };
    let mut shell = Shell::new(name, Vec::new());
    let status = match words.first().map(Vec::as_slice) {
        Some(b"--help") => return print(&shell, HELP),
        Some(b"--version") => {
            let version = format!("psh (Breenix Wonderland) {}\n", env!("CARGO_PKG_VERSION"));
            return print(&shell, &version);
        }
        _ => start(&mut shell, words),
    };
    ExitCode::from((status & 0xff) as u8)
}

fn print(shell: &Shell, text: &str) -> ExitCode {
    let status = builtins::write_out(shell, b"psh", text.as_bytes());
    status.map_or(ExitCode::FAILURE, |status| ExitCode::from(status as u8))
}

/// Report a problem before the first command, where there is no line yet.
fn complain(shell: &Shell, message: &[u8]) {
    shell.error_text(&[&shell.name[..], b": ", message, b"\n"].concat());
}

fn start(shell: &mut Shell, mut words: Vec<Vec<u8>>) -> i32 {
    shell.set_option(Opt::HashAll as usize, true);
    let parsed = match options::parse(shell, &words, b"cis") {
        Ok(parsed) => parsed,
        Err(message) => {
            complain(shell, &message);
            shell.error_text(b"Try 'psh --help' for more information.\n");
            return TROUBLE.into();
        }
    };
    let Parsed {
        used, invocation, ..
    } = parsed;
    words.drain(..used);
    let has = |letter| invocation.contains(&letter);
    shell.from_string = has(b'c');
    let from_stdin = !has(b'c') && (has(b's') || words.is_empty());
    shell.from_stdin = from_stdin;
    shell.interactive =
        has(b'i') || from_stdin && words.is_empty() && bu_sys::isatty_fd(0) && bu_sys::isatty_fd(2);
    shell.start_environment();
    let (mut input, label) = if has(b'c') {
        if words.is_empty() {
            complain(shell, b"-c: option requires an argument");
            return TROUBLE.into();
        }
        let text = words.remove(0);
        if !words.is_empty() {
            shell.name = words.remove(0);
            shell.source.clone_from(&shell.name);
        }
        (Input::text(text, 1), "-c")
    } else if from_stdin {
        (Input::stdin(), "")
    } else {
        let own = std::mem::replace(&mut shell.name, words.remove(0));
        shell.source.clone_from(&shell.name);
        let text = match read_script(shell) {
            Ok(text) => text,
            Err((reason, status)) => {
                let script = std::mem::replace(&mut shell.name, own);
                complain(shell, &[&script[..], b": ", reason.as_bytes()].concat());
                return status.into();
            }
        };
        (Input::text(text, 1), "")
    };
    shell.parameters = words;
    shell.session = shell.interactive;
    if shell.interactive {
        let ignored = Inherited::save().and_then(|actions| {
            shell.inherited = actions;
            ignore_signals()
        });
        if let Err(error) = ignored {
            complain(shell, file_error(&error).as_bytes());
        }
        read_env(shell);
    }
    loop {
        let result = shell.run(&mut input, label);
        // `set -o ignoreeof` asks for `exit` instead of the end of the file.
        if result.is_err() || !shell.interactive || !input.is_stdin() {
            break;
        }
        if shell.option(Opt::IgnoreEof) && bu_sys::isatty_fd(0) {
            shell.error_text(b"Use \"exit\" to leave the shell.\n");
            input = Input::stdin();
            continue;
        }
        shell.error_text(b"exit\n");
        break;
    }
    shell.status
}

/// Read the script file, trying `PATH` for a name that is not found here.
/// Returns its text. Messages name the path, and `$0` stays as given.
fn read_script(shell: &mut Shell) -> Result<Vec<u8>, (String, u8)> {
    let script = shell.name.clone();
    let open = |path: &[u8]| fs::read(OsStr::from_bytes(path));
    let mut result = open(&script);
    let missing = matches!(&result, Err(e) if e.kind() == io::ErrorKind::NotFound);
    if missing && !script.contains(&b'/') {
        let path = shell.value(b"PATH").unwrap_or_default();
        if let exec::Found::Path(path) = exec::search(&script, &path) {
            result = open(&path);
            shell.source = path;
        }
    }
    let (reason, status) = match result {
        Ok(text) if exec::is_binary(&text) => {
            ("cannot execute binary file".to_owned(), CANNOT_EXECUTE)
        }
        Ok(text) => return Ok(text),
        Err(error) => {
            let missing = error.kind() == io::ErrorKind::NotFound;
            let status = if missing { NOT_FOUND } else { CANNOT_EXECUTE };
            (file_error(&error), status)
        }
    };
    Err((reason, status))
}

/// An interactive shell runs the file that `ENV` names, unless its privilege
/// was raised.
fn read_env(shell: &mut Shell) {
    let (real, effective) = bu_sys::user_ids();
    if real != effective || bu_sys::real_gid() != bu_sys::effective_gid() {
        return;
    }
    let Some(name) = shell.value(b"ENV").filter(|name| !name.is_empty()) else {
        return;
    };
    let Ok(name) = shell.expand_prompt(name) else {
        return;
    };
    match fs::read(OsStr::from_bytes(&name)) {
        Ok(text) => {
            // A failure in the file does not end the session.
            let _ = shell.run(&mut Input::text(text, 1), "");
        }
        Err(error) => complain(
            shell,
            &[&name[..], b": ", file_error(&error).as_bytes()].concat(),
        ),
    }
}
