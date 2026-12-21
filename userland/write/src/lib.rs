//! POSIX write and util-linux write(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::Flag, Spec};
use bu_sys::{
    handlers::caught,
    signal::{sigaction, Sigaction, SIGINT},
};
use bu_utmp::{self as db, message, Record};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    process::ExitCode,
};

#[cfg(test)]
mod tests;

const HELP: &str = "Usage: write USER [TTY]
Send input to a login terminal until EOF or interrupt.
Omit TTY to select the least idle terminal accepting messages.
  -h, --help       Show usage
  -V, --version    Show the release
";

fn choose_login<'a, T>(
    records: &'a [Record],
    user: &[u8],
    line: Option<&[u8]>,
    mut open: impl FnMut(&Record) -> Option<(T, i128)>,
) -> Result<(T, &'a [u8], usize), &'static [u8]> {
    let mut count = 0;
    let mut best = None;
    for record in records
        .iter()
        .filter(|r| r.active() && r.user == user && line.is_none_or(|l| r.line == l))
    {
        count += 1;
        if let Some((file, time)) = open(record) {
            if best.as_ref().is_none_or(|&(_, _, t)| time > t) {
                best = Some((file, record.line.as_slice(), time));
            }
        }
    }
    best.map(|(file, line, _)| (file, line, count))
        .ok_or(if count == 0 {
            b" is not logged in"
        } else {
            b" has messages disabled"
        })
}

#[derive(Debug)]
enum Denied {
    Sender,
    Recipient(&'static [u8]),
}

fn select_terminal<'a>(
    records: &'a [Record],
    user: &[u8],
    line: Option<&[u8]>,
    root: bool,
    sender: Option<std::os::fd::BorrowedFd<'_>>,
) -> Result<(File, &'a [u8], usize), Denied> {
    let target = choose_login(records, user, line, |r| {
        let (tty, meta) = message::terminal(r, false).ok()?;
        if !root && meta.mode() & 0o020 == 0 {
            return None;
        }
        let time = i128::from(meta.atime()) * 1_000_000_000 + i128::from(meta.atime_nsec());
        Some((tty, time))
    })
    .map_err(Denied::Recipient)?;
    if !root {
        let fd = sender.ok_or(Denied::Sender)?;
        let file = File::from(fd.try_clone_to_owned().map_err(|_| Denied::Sender)?);
        if file.metadata().map_err(|_| Denied::Sender)?.mode() & 0o020 == 0 {
            return Err(Denied::Sender);
        }
    }
    Ok(target)
}

fn copy_message(tty: &mut File, mut input: impl Read) -> io::Result<()> {
    let mut buf = [0; 4096];
    let mut pending = 0;
    while caught(SIGINT) == 0 {
        match input.read(&mut buf[pending..]) {
            Ok(0) => break,
            Ok(n) => {
                let end = pending + n;
                // Only an incomplete trailing scalar can span reads.
                let split = (end.saturating_sub(3)..end)
                    .find(|&i| {
                        std::str::from_utf8(&buf[i..end])
                            .is_err_and(|e| e.error_len().is_none() && e.valid_up_to() == 0)
                    })
                    .unwrap_or(end);
                tty.write_all(&message::printable(&buf[..split]))?;
                buf.copy_within(split..end, 0);
                pending = end - split;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted && caught(SIGINT) != 0 => break,
            Err(e) => return Err(e),
        }
    }
    tty.write_all(&message::printable(&buf[..pending]))?;
    tty.write_all(b"EOF\n")
}

fn run(args: &[OsString]) -> io::Result<ExitCode> {
    let mut err = io::stderr().lock();
    let parsed = match bu_opt::getopt_native(
        &[
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        args,
    ) {
        Ok(p) => p,
        Err(e) => {
            err.write_all(
                &[
                    b"write: ".as_slice(),
                    e.as_bytes(),
                    b"\nTry 'write --help' for more information.\n",
                ]
                .concat(),
            )?;
            return Ok(ExitCode::FAILURE);
        }
    };
    if let Some(option) = parsed.options.first() {
        if option.name == "help" {
            bu_sys::Stdout.write_all(HELP.as_bytes())?;
        } else {
            writeln!(
                bu_sys::Stdout,
                "{}",
                bu_diag::version_line("write", env!("CARGO_PKG_VERSION"))
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    let (user, line) = match parsed.operands.as_slice() {
        [user] => (user.as_bytes(), None),
        [user, line] => (
            user.as_bytes(),
            Some(
                line.as_bytes()
                    .strip_prefix(b"/dev/")
                    .unwrap_or(line.as_bytes()),
            ),
        ),
        _ => {
            writeln!(err, "Try 'write --help' for more information.")?;
            return Ok(ExitCode::FAILURE);
        }
    };
    let records = db::current(None)?;
    use std::{io::IsTerminal, os::fd::AsFd};
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let sender = [stdin.as_fd(), stdout.as_fd(), stderr.as_fd()]
        .into_iter()
        .find(IsTerminal::is_terminal);
    let (mut tty, chosen, count) =
        match select_terminal(&records, user, line, bu_sys::user_ids().0 == 0, sender) {
            Ok(found) => found,
            Err(Denied::Sender) => {
                writeln!(err, "write: you have write permission turned off")?;
                return Ok(ExitCode::FAILURE);
            }
            Err(Denied::Recipient(reason)) => {
                err.write_all(&[b"write: ".as_slice(), user, reason].concat())?;
                if let Some(line) = line {
                    err.write_all(&[b" on ".as_slice(), line].concat())?;
                }
                writeln!(err)?;
                return Ok(ExitCode::FAILURE);
            }
        };
    if count > 1 {
        bu_sys::Stdout.write_all(&[b"Writing to ".as_slice(), chosen, b"\n"].concat())?;
    }
    let (from, source) = message::sender();
    let time = db::date(&db::zone(), db::now(), "%H:%M");
    let input = File::from(std::os::fd::AsFd::as_fd(&io::stdin()).try_clone_to_owned()?);
    sigaction(SIGINT, Some(&Sigaction::counted()), None)?;
    tty.write_all(
        &[
            b"\n\x07\x07Message from ".as_slice(),
            &from,
            b" on ",
            &source,
            b" at ",
            time.as_bytes(),
            b" ...\n",
        ]
        .concat(),
    )?;
    if std::io::IsTerminal::is_terminal(&io::stderr()) {
        err.write_all(b"\x07\x07")?;
        err.flush()?;
    }
    copy_message(&mut tty, input)?;
    Ok(ExitCode::SUCCESS)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(&argv.skip(1).collect::<Vec<_>>()).unwrap_or_else(|e| bu_sys::finish("write", Err(e)))
}
