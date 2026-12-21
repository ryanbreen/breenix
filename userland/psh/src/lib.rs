//! psh, the POSIX shell, following POSIX.1-2024 XCU chapter 2 and sh(1p).
//! Messages and unspecified details follow `bash --posix`, observed as a
//! black box.
#![forbid(unsafe_code)]
use bu_diag::{file_error, Diagnostics, CANNOT_EXECUTE, NOT_FOUND, TROUBLE};
use input::Input;
use options::Parsed;
use script::Script;
use shell::{Opt, Shell, Unwind};
use std::{ffi::OsString, io, ops::ControlFlow, os::unix::ffi::OsStringExt, process::ExitCode};
use traps::Session;

mod arith;
mod ast;
mod builtins;
mod condition;
mod directory;
mod edit;
mod exec;
mod expand;
mod fc;
mod input;
mod jobs;
mod options;
mod parser;
mod pattern;
mod quote;
mod redirect;
mod script;
mod shell;
mod traps;
mod umask;

const HELP: &str = "\
Usage: psh [OPTION]... [SCRIPT [ARG]...]
       psh [OPTION]... -c COMMANDS [NAME [ARG]...]
       psh [OPTION]... -s [ARG]...
       sh and ash name the same shell.
Run shell commands from a script, a string, or standard input.

  -c  Read the commands from the first operand; NAME becomes $0
  -i  Prompt for commands, as on a terminal
  -l  Start as a login shell: run /etc/profile and ~/.profile first.
      So does a name that begins with a hyphen, as login gives it
  -s  Read standard input, and use the operands as $1, $2, ...

Settings, which set can also change. A plus sign turns one off:
  -a  Export each variable that is assigned
  -b  Report a background job as soon as it ends
  -C  Keep > from replacing a regular file (>| still does)
  -e  Exit when a command fails
  -f  Do not expand pathname patterns
  -h  Remember where commands are
  -m  Control jobs, which is the default for -i on a terminal
  -n  Check the syntax without running commands
  -u  Treat an unset parameter as an error
  -v  Show the input as it is read
  -x  Show each command before it runs
  -o NAME  Set an option by name: allexport, errexit, hashall, ignoreeof,
      monitor, noclobber, noexec, noglob, nolog, notify, nounset, pipefail,
      verbose, vi, or xtrace. Alone, list the settings

  --help     Show this guide
  --version  Show the version
";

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
            let version = format!(
                "{}\n",
                bu_diag::version_line("psh", env!("CARGO_PKG_VERSION"))
            );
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
    // login, su, and sshd mark the shell that begins a session this way.
    let hyphen = shell.name.starts_with(b"-");
    let parsed = match options::parse(shell, &words, b"cisl") {
        Ok(parsed) => parsed,
        Err(message) => {
            complain(shell, &message);
            shell.error_text(b"Try 'psh --help' for more information.\n");
            return TROUBLE.into();
        }
    };
    let Parsed {
        used,
        invocation,
        monitor,
        ..
    } = parsed;
    words.drain(..used);
    let has = |letter| invocation.contains(&letter);
    shell.from_string = has(b'c');
    let from_stdin = !has(b'c') && (has(b's') || words.is_empty());
    shell.from_stdin = from_stdin;
    shell.interactive =
        has(b'i') || from_stdin && words.is_empty() && bu_sys::isatty_fd(0) && bu_sys::isatty_fd(2);
    shell.start_environment();
    let (input, label) = if has(b'c') {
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
        let script = match open_script(shell) {
            Ok(script) => script,
            Err((reason, status)) => {
                let script = std::mem::replace(&mut shell.name, own);
                complain(shell, &[&script[..], b": ", reason.as_bytes()].concat());
                return status.into();
            }
        };
        shell.scripts.push(script);
        (Input::script(), "")
    };
    shell.parameters = words;
    shell.session = shell.interactive;
    shell.traps.locked = !shell.interactive;
    shell.traps.enter(Session {
        interactive: shell.interactive,
        control: false,
    });
    if monitor.unwrap_or(shell.interactive) {
        let on = shell.start_control();
        if !on && monitor.is_some() {
            complain(shell, b"no terminal for job control");
        }
        shell.set_option(Opt::Monitor as usize, on);
    }
    let mut ended = (hyphen || has(b'l')) && read_profiles(shell).is_break();
    if !ended && shell.interactive {
        ended = read_env(shell).is_break();
    }
    if !ended {
        read_commands(shell, input, label);
    }
    shell.run_exit_trap();
    if shell.interactive {
        shell.hang_up();
    }
    shell.release_terminal();
    shell.status
}

/// Run the commands of the input until it ends or one of them leaves the shell.
fn read_commands(shell: &mut Shell, mut input: Input, label: &str) {
    loop {
        let result = shell.run(&mut input, label);
        // A script goes on with its next line after a job that stopped.
        if matches!(result, Err(Unwind::Interrupt)) && (input.is_stdin() || !shell.interactive) {
            input.discard_line();
            continue;
        }
        // `set -o ignoreeof` asks for `exit` instead of the end of the file.
        if result.is_err() || !shell.interactive || !input.is_stdin() {
            break;
        }
        if shell.option(Opt::IgnoreEof) && bu_sys::isatty_fd(0) {
            shell.error_text(b"Use \"exit\" to leave the shell.\n");
            input = Input::stdin();
            continue;
        }
        if !shell.may_leave() {
            input = Input::stdin();
            continue;
        }
        shell.error_text(b"exit\n");
        break;
    }
}

/// Open the script file, trying `PATH` for a name that is not found here.
/// Messages name the path, and `$0` stays as given.
fn open_script(shell: &mut Shell) -> Result<Script, (String, u8)> {
    let script = shell.name.clone();
    let open = |path: &[u8]| {
        let mut script = Script::open(path)?;
        Ok((script.is_binary()?, script))
    };
    let mut result = open(&script);
    let missing = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    if result.as_ref().is_err_and(missing) && !script.contains(&b'/') {
        let path = shell.value(b"PATH").unwrap_or_default();
        if let exec::Found::Path(path) = exec::search(&script, &path) {
            result = open(&path);
            shell.source = path;
        }
    }
    let (reason, status) = match result {
        Ok((true, _)) => ("cannot execute binary file".to_owned(), CANNOT_EXECUTE),
        Ok((false, script)) => return Ok(script),
        Err(error) => {
            let status = if missing(&error) {
                NOT_FOUND
            } else {
                CANNOT_EXECUTE
            };
            (file_error(&error), status)
        }
    };
    Err((reason, status))
}

/// An interactive shell runs the file that `ENV` names, unless its privilege
/// was raised.
fn read_env(shell: &mut Shell) -> ControlFlow<()> {
    if edit::raised() {
        return ControlFlow::Continue(());
    }
    let Some(name) = shell.value(b"ENV").filter(|name| !name.is_empty()) else {
        return ControlFlow::Continue(());
    };
    let Ok(name) = shell.expand_prompt(name) else {
        return ControlFlow::Continue(());
    };
    read_file(shell, &name, false)
}

/// A login shell runs the system's profile, and then the user's own.
fn read_profiles(shell: &mut Shell) -> ControlFlow<()> {
    read_file(shell, b"/etc/profile", true)?;
    let home = shell.value(b"HOME").filter(|home| !home.is_empty());
    match home {
        Some(home) if !edit::raised() => {
            read_file(shell, &[&home[..], b"/.profile"].concat(), true)
        }
        _ => ControlFlow::Continue(()),
    }
}

/// Run a file before the first command. A failure in it does not end the
/// session, and `exit` does.
fn read_file(shell: &mut Shell, name: &[u8], optional: bool) -> ControlFlow<()> {
    match Script::open(name) {
        Ok(script) => {
            shell.scripts.push(script);
            // `return` ends the file, as in one that `.` reads.
            shell.returns += 1;
            let result = shell.run(&mut Input::script(), "");
            shell.returns -= 1;
            shell.scripts.pop();
            if matches!(result, Err(Unwind::Exit)) {
                return ControlFlow::Break(());
            }
        }
        Err(error) if optional && error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => complain(
            shell,
            &[name, b": ", file_error(&error).as_bytes()].concat(),
        ),
    }
    ControlFlow::Continue(())
}
