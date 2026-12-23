//! bzless and bzmore of bzip2, and xzless, xzmore, lzless, and lzmore of XZ
//! Utils. xzless and lzless are less with an input preprocessor. The others
//! show one file after another, each in a pager of its own.
use super::pager;
use bu_expand::{Family, Format, Input};
use bu_screen::{Event, InputMode, Terminal};
use bu_sys::signal::{sigaction, Sigaction, SIGINT, SIGQUIT};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, IsTerminal, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

/// `||` lets less tell an empty file from a failure, and `-` has it expand
/// standard input too. xz -f copies data in no format it knows.
const PREPROCESSOR: &str = "||-xz --format=auto -cdfqQ -- %s";
/// xzless(1), LESSMETACHARS: the characters special to the shell.
const METACHARACTERS: &str = " \t\n';*?\"()<>[|&^\x60#\\$%=~]";

pub fn page(name: &str, version: &str, mut args: Vec<OsString>) -> io::Result<u8> {
    let less = matches!(name, "xzless" | "lzless");
    if let Some(first) = args.first() {
        if first == "--help" {
            let text = help(name);
            bu_diag::stdout(|out| out.write_all(text.as_bytes()))?;
            return Ok(0);
        }
        if first == "--version" {
            bu_diag::stdout(|out| writeln!(out, "{}", bu_diag::version_line(name, version)))?;
            return Ok(0);
        }
        if first == "--" && !less {
            args.remove(0);
        }
    }
    if less {
        let mut cmd = Command::new("less");
        cmd.env("LESSOPEN", PREPROCESSOR);
        if env::var_os("LESSMETACHARS").is_none() {
            cmd.env("LESSMETACHARS", METACHARACTERS);
        }
        return Err(cmd.args(args).exec());
    }
    let browser = Browser {
        name,
        family: if name.starts_with("bz") {
            Family::Bzip2
        } else {
            Family::Xz
        },
        terminal: io::stdout().is_terminal(),
    };
    match browser.all(&args) {
        // Nobody reads the output any more, which needs no message.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(1),
        result => result,
    }
}

fn help(name: &str) -> String {
    let (options, formats, more) = match name {
        "xzless" | "lzless" => (
            "[LESS-OPTION]... ",
            "xz, lzma, or plain",
            "Options go to less. Use -- before a name beginning with a dash.",
        ),
        "xzmore" | "lzmore" => (
            "[--] ",
            "xz, lzma, or plain",
            "PAGER names the pager and its options. The default is more.",
        ),
        "bzless" => ("[--] ", "bzip2 or plain", "The pager is less."),
        _ => ("[--] ", "bzip2 or plain", "The pager is more."),
    };
    format!("Usage: {name} {options}[FILE]...\nPage {formats} text.\n{more}\n")
}

struct Browser<'a> {
    name: &'a str,
    family: Family,
    /// Standard output is a terminal, so there is someone to ask.
    terminal: bool,
}

/// What the key at the next-file prompt asks for.
enum Next {
    Show,
    Skip,
    Quit,
}

impl Browser<'_> {
    fn all(&self, files: &[OsString]) -> io::Result<u8> {
        if self.terminal {
            // The interrupt key is for the pager, which starts with the
            // default action. This command waits for it either way.
            for sig in [SIGINT, SIGQUIT] {
                let mut old = Sigaction::default();
                sigaction(sig, Some(&Sigaction::counted()), Some(&mut old))?;
                if old.handler == Sigaction::ignore().handler {
                    sigaction(sig, Some(&old), None)?;
                }
            }
        }
        let dash = OsStr::new("-");
        if files.is_empty() {
            if io::stdin().is_terminal() {
                return Err(io::Error::other(format!(
                    "missing file name; try '{} --help' for help",
                    self.name
                )));
            }
            return Ok(match Input::open(self.own(), dash) {
                Ok(input) => u8::from(!self.show(input)?),
                Err(failure) => {
                    failure.report();
                    1
                }
            });
        }
        let bzip2 = self.family == Family::Bzip2;
        let mut status = 0;
        let mut shown = false;
        for file in files {
            let mut input = Input::open(self.own(), &self.find(file));
            if !bzip2 {
                // xzmore names a missing file and goes on without a prompt
                // or a heading (case missing). bzmore gives it both.
                input = match input {
                    Err(failure) => {
                        failure.report();
                        continue;
                    }
                    input => input,
                };
            }
            if shown && (self.terminal || bzip2) {
                match self.prompt(file)? {
                    Next::Show => {}
                    Next::Skip => continue,
                    Next::Quit => break,
                }
            }
            shown = true;
            self.write(&[b"------> ", file.as_bytes(), b" <------\n"])?;
            match input {
                Ok(input) => {
                    if !self.show(input)? {
                        status = 1;
                    }
                }
                Err(failure) => failure.report(),
            }
        }
        Ok(status)
    }

    /// The format of xz -cdf or bzip2 -cdf, which also copy plain data.
    fn own(&self) -> Format {
        match self.family {
            Family::Bzip2 => Format::Bzip2,
            Family::Xz => Format::Xz,
        }
    }

    /// bzmore(1): "If a file does not exist, bzmore looks for a file of the
    /// same name with the addition of a .bz2 suffix."
    fn find(&self, file: &OsStr) -> OsString {
        if self.family == Family::Bzip2 && file != "-" && !Path::new(file).exists() {
            let mut packed = file.to_owned();
            packed.push(".bz2");
            if Path::new(&packed).exists() {
                return packed;
            }
        }
        file.to_owned()
    }

    fn write(&self, parts: &[&[u8]]) -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(&parts.concat())?;
        out.flush()
    }

    /// Show one input. The result is false if its data are damaged.
    fn show(&self, input: Input) -> io::Result<bool> {
        let result = if self.family == Family::Bzip2 && !self.terminal {
            // bzmore(1): "If the standard output is not a teletype, then
            // bzmore acts just like bzcat".
            input.copy(io::stdout().lock())
        } else {
            let mut cmd = match (self.family, self.name) {
                (Family::Xz, _) => pager("more"),
                (_, "bzless") => Command::new("less"),
                _ => Command::new("more"),
            };
            let program = cmd.get_program().to_owned();
            let mut child = cmd.stdin(Stdio::piped()).spawn().map_err(|e| {
                let program = program.to_string_lossy();
                io::Error::new(e.kind(), format!("{program}: {}", bu_diag::file_error(&e)))
            })?;
            let stream = child.stdin.take().expect("the pipe was requested");
            let result = input.copy(stream);
            child.wait()?;
            result
        };
        match result {
            Err(failure) if !failure.is_closed_pipe() => {
                failure.report();
                Ok(false)
            }
            // The reader of our own output is gone, so nothing can be shown.
            Err(failure) if !self.terminal && self.family == Family::Bzip2 => {
                Err(io::Error::from(failure.error().kind()))
            }
            _ => Ok(true),
        }
    }

    fn prompt(&self, file: &OsStr) -> io::Result<Next> {
        // Take the terminal before the prompt invites a key, so that neither
        // an early key nor an early interrupt is lost.
        let terminal = if self.terminal {
            Terminal::open_input(InputMode::Prompt).ok()
        } else {
            None
        };
        self.write(&[b"--More--(Next file: ", file.as_bytes(), b") "])?;
        let key = terminal.map(key).transpose()?.flatten();
        self.write(&[b"\n"])?;
        // bzmore(1): q and e exit, and s skips the next file.
        Ok(match key {
            Some(b'q' | b'e') => Next::Quit,
            Some(b's') => Next::Skip,
            _ => Next::Show,
        })
    }
}

/// One key from the terminal, without an echo. None at the end of its input.
fn key(mut terminal: Terminal) -> io::Result<Option<u8>> {
    loop {
        match terminal.wait(Duration::MAX)? {
            Event::Key(byte) => return Ok(Some(byte)),
            Event::Suspend => terminal.suspend()?,
            Event::Resize | Event::Timeout => {}
            Event::Eof => return Ok(None),
            Event::Signal(sig) => {
                // Restore the terminal, and then end as the signal would have.
                drop(terminal);
                sigaction(sig, Some(&Sigaction::default()), None)?;
                bu_sys::process::kill(std::process::id() as i32, sig)?;
                return Ok(Some(b'q'));
            }
        }
    }
}
