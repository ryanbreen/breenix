//! unshar(1): find the shell archives in mail messages and other files, and
//! unpack each by feeding it to the shell. The archive's text, from the line
//! that starts it, goes to /bin/sh on standard input, and nothing else is run.
#![forbid(unsafe_code)]
mod scan;

use bu_opt::{Arg, Spec};
use scan::{Archives, Outcome};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, ExitCode, Stdio},
};

const HELP: &str = "Usage: unshar [OPTION]... [FILE]...
Unpack the shell archives in each FILE, or in standard input, by feeding them
to the shell. Text before an archive, such as a mail header, is skipped.
An archive is a program: unpack only those you trust.

  -d, --directory=DIR    unpack in DIR
  -c, --overwrite        have the archives overwrite existing files
  -f, --force            the same as -c
  -E, --split-at=MARK    an archive ends with a line that starts with MARK, and
                         another may follow in the same FILE
  -e, --exit-0           the same as --split-at='exit 0'
  -D, --debug            have the shell show the commands it runs
  -h, --help             show this help
  -v, --version          show the version";

const OPTIONS: &[Spec] = &[
    Spec::new("directory", Some('d'), Arg::Required),
    Spec::new("overwrite", Some('c'), Arg::Flag),
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("split-at", Some('E'), Arg::Required),
    Spec::new("exit-0", Some('e'), Arg::Flag),
    Spec::new("debug", Some('D'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
];

// unshar(1), EXIT STATUS. A missing input exits with sysexits(3)'s EX_NOINPUT.
const USAGE: u8 = 1;
const SHELL: u8 = 2;
const DIRECTORY: u8 = 4;
const NO_INPUT: u8 = 66;

const SH: &str = "/bin/sh";

#[derive(Default)]
struct Settings<'a> {
    directory: Option<&'a OsStr>,
    overwrite: bool,
    debug: bool,
    mark: Option<&'a [u8]>,
}

fn say(message: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "unshar: {message}");
}

fn usage(message: &OsStr) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = err
        .write_all(&[b"unshar: ", message.as_bytes(), b"\n"].concat())
        .and_then(|()| writeln!(err, "Try 'unshar --help' for more information."));
    ExitCode::from(USAGE)
}

/// Run the shell on one archive. The shell's own status says nothing about
/// unshar's, as in the reference.
fn unpack(archive: &[u8], settings: &Settings) -> io::Result<()> {
    let mut shell = Command::new(SH);
    if settings.overwrite {
        shell.args(["-s", "-", "-c"]);
    }
    if let Some(directory) = settings.directory {
        shell.current_dir(directory);
    }
    let mut child = shell.stdin(Stdio::piped()).spawn()?;
    let mut input = child.stdin.take().expect("standard input is a pipe");
    let written = if settings.debug {
        input.write_all(b"set -x\n")
    } else {
        Ok(())
    }
    .and_then(|()| input.write_all(archive));
    drop(input);
    child.wait()?;
    match written {
        // The archive ended the shell before its last line.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

/// Unpack each archive in `text`, which came from `name`. `announce` is told
/// before each.
fn file(
    text: &[u8],
    name: &OsStr,
    settings: &Settings,
    announce: &mut impl FnMut(&OsStr),
) -> io::Result<()> {
    let shown = name.to_string_lossy();
    let mut found = false;
    let mut archives = Archives::new(text, settings.mark);
    loop {
        match archives.next() {
            Outcome::Archive(archive) => {
                found = true;
                announce(name);
                unpack(archive, settings)?;
            }
            // Text after the last archive is no fault.
            _ if found => return Ok(()),
            Outcome::Source => {
                say(format_args!(
                    "{shown} looks like raw C code, not a shell archive"
                ));
                return Ok(());
            }
            Outcome::Cut => {
                say(format_args!(
                    "Found no shell commands after cut line in {shown}"
                ));
                return Ok(());
            }
            Outcome::Nothing => {
                say(format_args!("Found no shell commands in {shown}"));
                return Ok(());
            }
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(message) => return usage(&message),
    };
    let mut settings = Settings::default();
    let mut exit_0 = false;
    for option in &parsed.options {
        let printed = match option.name {
            "directory" => {
                settings.directory = option.value;
                continue;
            }
            "overwrite" | "force" => {
                settings.overwrite = true;
                continue;
            }
            "split-at" => {
                settings.mark = option.value.map(OsStr::as_bytes);
                continue;
            }
            "exit-0" => {
                exit_0 = true;
                continue;
            }
            "debug" => {
                settings.debug = true;
                continue;
            }
            "help" => bu_diag::stdout(|out| writeln!(out, "{HELP}")),
            _ => bu_diag::print_version("unshar", env!("CARGO_PKG_VERSION")),
        };
        return finish(printed, 0);
    }
    if exit_0 {
        if settings.mark.is_some() {
            return usage(OsStr::new("the 'exit-0' and 'split-at' options conflict"));
        }
        settings.mark = Some(b"exit 0");
    }
    if let Some(directory) = settings.directory {
        // The shell starts there, so that its name needs no quoting.
        if let Err(e) = std::fs::read_dir(directory) {
            let name = directory.to_string_lossy();
            say(format_args!("{name}: {}", bu_diag::file_error(&e)));
            return ExitCode::from(DIRECTORY);
        }
    }
    let mut files = parsed.operands;
    if files.is_empty() {
        if bu_sys::isatty_fd(0) {
            return usage(OsStr::new("standard input is a terminal; name a file"));
        }
        files.push(OsStr::new("-"));
    }

    // The name of each archive's file, for standard output. On a terminal it
    // comes before what the archive prints. The reference otherwise buffers
    // the names until it ends, which leaves a script's output in one piece.
    let terminal = bu_sys::isatty_fd(1);
    let mut names = Vec::new();
    let mut failed = Ok(());
    let mut announce = |name: &OsStr| {
        names.extend([name.as_bytes(), b":\n"].concat());
        if terminal && failed.is_ok() {
            failed = bu_diag::stdout(|out| out.write_all(&names));
            names.clear();
        }
    };
    let mut status = 0;
    for name in files {
        let mut text = Vec::new();
        let (read, name) = if name == "-" {
            let read = io::stdin().lock().read_to_end(&mut text);
            (read, OsStr::new("standard input"))
        } else {
            let opened = std::fs::File::open(Path::new(name));
            (
                opened.and_then(|mut file| file.read_to_end(&mut text)),
                name,
            )
        };
        match read {
            // A directory holds no shell commands.
            Err(e) if e.kind() != io::ErrorKind::IsADirectory => {
                let reason = bu_diag::file_error(&e);
                let name = name.to_string_lossy();
                if e.kind() == io::ErrorKind::NotFound {
                    let number = e.raw_os_error().unwrap_or_default();
                    let _ = writeln!(io::stderr(), "fs error {number} ({reason}) stat-ing {name}");
                } else {
                    say(format_args!("{name}: {reason}"));
                }
                status = NO_INPUT;
                continue;
            }
            _ => {}
        }
        if let Err(e) = file(&text, name, &settings, &mut announce) {
            say(format_args!("{SH}: {}", bu_diag::file_error(&e)));
            status = SHELL;
            break;
        }
    }
    let printed = failed.and_then(|()| bu_diag::stdout(|out| out.write_all(&names)));
    finish(printed, status)
}

fn finish(printed: io::Result<()>, status: u8) -> ExitCode {
    match printed {
        Ok(()) => ExitCode::from(status),
        Err(e) => {
            say(e);
            ExitCode::from(USAGE)
        }
    }
}
