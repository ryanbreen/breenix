//! GNU gzip zdiff(1) and zcmp(1), bzip2's bzdiff(1), and XZ Utils' xzdiff(1).
//! The child owns the comparison and its output. Only the input side of each pipe belongs to this wrapper.
#![forbid(unsafe_code)]
use bu_expand::{Family, Input};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, ExitStatus, Stdio},
    thread,
};

// GNU Diffutils manual, Options to diff and Invoking cmp. Skip required
// option values even when a detached argument starts with a dash.
fn consumes_next(word: &[u8], cmp: bool) -> bool {
    if word.starts_with(b"--") {
        return if cmp {
            matches!(word, b"--bytes" | b"--ignore-initial")
        } else {
            matches!(
                word,
                b"--palette"
                    | b"--width"
                    | b"--show-function-line"
                    | b"--label"
                    | b"--tabsize"
                    | b"--exclude"
                    | b"--exclude-from"
                    | b"--starting-file"
                    | b"--from-file"
                    | b"--to-file"
                    | b"--ignore-matching-lines"
                    | b"--ifdef"
                    | b"--old-group-format"
                    | b"--new-group-format"
                    | b"--changed-group-format"
                    | b"--unchanged-group-format"
                    | b"--line-format"
                    | b"--old-line-format"
                    | b"--new-line-format"
                    | b"--unchanged-line-format"
                    | b"--horizon-lines"
                    | b"--context-lines"
                    | b"--unified-lines"
            )
        };
    }
    let required: &[u8] = if cmp { b"in" } else { b"CUWFLxXSID" };
    word.iter().position(|c| required.contains(c)) == Some(word.len() - 1)
}

/// The package whose command this is. It sets the formats and the interface.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gzip,
    Helper(Family),
}

fn kind(name: &str) -> Kind {
    match name.as_bytes() {
        [b'b', b'z', ..] => Kind::Helper(Family::Bzip2),
        [b'x' | b'l', b'z', ..] => Kind::Helper(Family::Xz),
        _ => Kind::Gzip,
    }
}

/// Why a comparison did not start.
enum Refusal {
    /// The rest of the diagnostic, after the command's name.
    Reason(OsString),
    /// bzdiff 1.0.8 writes its refusals to standard output, with status 1
    /// (case missing).
    Output(OsString),
    /// Already described in the words of the format's command.
    Reported,
}
impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Self {
        Self::Reason(e.to_string().into())
    }
}

enum Stream {
    Gzip(gzip::Input),
    Helper(Input),
}
impl Stream {
    fn feed(self, output: impl Write) -> bool {
        match self {
            Self::Gzip(input) => match input.filter(output) {
                Ok(()) => true,
                Err(e) => e.kind() == io::ErrorKind::BrokenPipe,
            },
            Self::Helper(input) => match input.feed(output) {
                Ok(()) => true,
                Err(failure) if failure.is_closed_pipe() => true,
                Err(failure) => {
                    failure.report();
                    false
                }
            },
        }
    }
}

enum Operand<'a> {
    /// Expanded here, and read by the child from a pipe.
    Stream(Stream),
    /// Read by the child under its own name.
    Plain(&'a OsStr),
}

fn joined(parts: &[&[u8]]) -> OsString {
    OsStr::from_bytes(&parts.concat()).to_owned()
}

impl Kind {
    fn open(self, file: &OsStr) -> Result<Stream, Refusal> {
        match self {
            Self::Gzip => gzip::Input::open(file)
                .map(Stream::Gzip)
                .map_err(|(path, e)| {
                    let name = bu_diag::input_name(path.as_os_str());
                    let reason = bu_diag::file_error(&e);
                    Refusal::Reason(format!("cannot open {name}: {reason}").into())
                }),
            Self::Helper(family) => {
                family.check(file)?;
                Input::open(family.reader(file), file)
                    .map(Stream::Helper)
                    .map_err(|failure| {
                        failure.report();
                        Refusal::Reported
                    })
            }
        }
    }

    /// The compressed file and the plain file that one operand stands for.
    fn pair(self, file: &OsStr) -> Result<(OsString, OsString), Refusal> {
        let appended = |suffix| (joined(&[file.as_bytes(), suffix]), file.to_owned());
        match self {
            Self::Gzip => Ok(match gzip::comparison_base(file) {
                Some(base) => (file.to_owned(), base.to_owned()),
                None => appended(b".gz"),
            }),
            Self::Helper(family) => match family.suffix(file) {
                Some((_, base)) => Ok((file.to_owned(), base)),
                None if family == Family::Bzip2 => {
                    // bzdiff(1): "the files compared are file1 and an
                    // uncompressed file1.bz2".
                    family.check(file)?;
                    Ok(appended(b".bz2"))
                }
                None => {
                    family.check(file)?;
                    Err(Refusal::Reason(joined(&[
                        file.as_bytes(),
                        b": Unknown compressed file name suffix",
                    ])))
                }
            },
        }
    }

    fn operand(self, file: &OsStr) -> Result<Operand<'_>, Refusal> {
        if let Self::Helper(family) = self {
            family.check(file)?;
            if file != "-" && family.suffix(file).is_none() && !family.recognizes(file)? {
                return Ok(Operand::Plain(file));
            }
        }
        self.open(file).map(Operand::Stream)
    }
}

/// What the operands of the bzip2 and XZ Utils commands must be.
trait Checks {
    fn check(self, file: &OsStr) -> Result<(), Refusal>;
    fn recognizes(self, file: &OsStr) -> Result<bool, Refusal>;
}
impl Checks for Family {
    /// Refuse a file that is not there before anything is compared.
    fn check(self, file: &OsStr) -> Result<(), Refusal> {
        if file == "-" {
            return Ok(());
        }
        let found = fs::metadata(file);
        match self {
            // bzdiff also refuses a directory. A pipe is as good as a file.
            Self::Bzip2 if !found.as_ref().is_ok_and(|m| !m.is_dir()) => {
                Err(Refusal::Output(joined(&[
                    file.as_bytes(),
                    b" not found or not a regular file",
                ])))
            }
            Self::Bzip2 => Ok(()),
            Self::Xz => match found {
                Ok(_) => Ok(()),
                Err(e) => Err(cannot_open(file, &e)),
            },
        }
    }

    /// bzdiff(1) and xzdiff(1) also expand a file whose name does not say
    /// that it is compressed. Only a regular file can be read twice.
    fn recognizes(self, file: &OsStr) -> Result<bool, Refusal> {
        if !fs::metadata(file).is_ok_and(|m| m.is_file()) {
            return Ok(false);
        }
        fs::File::open(file)
            .and_then(|mut f| self.holds(&mut f))
            .map_err(|e| cannot_open(file, &e))
    }
}

fn cannot_open(file: &OsStr, e: &io::Error) -> Refusal {
    let reason = bu_diag::file_error(e);
    Refusal::Reason(joined(&[
        b"cannot open ",
        file.as_bytes(),
        b": ",
        reason.as_bytes(),
    ]))
}

/// Run the comparison with one expanded stream on its standard input.
fn compare_one(mut cmd: Command, input: Stream, operands: [&OsStr; 2]) -> io::Result<(bool, u8)> {
    let mut child = cmd.args(operands).stdin(Stdio::piped()).spawn()?;
    let sent = input.feed(child.stdin.take().unwrap());
    Ok((sent, code(child.wait()?)))
}

fn code(status: ExitStatus) -> u8 {
    status.code().unwrap_or(2) as u8
}

fn compare_two(
    mut cmd: Command,
    kind: Kind,
    left: Stream,
    right: Stream,
) -> io::Result<(bool, u8)> {
    // Close our copy before writing so early cmp exits unblock both writers.
    let (reader, writer) = io::pipe()?;
    let mut operand = bu_sys::inherit_pipe(reader)?;
    // bzdiff reads the first file from standard input (case two), and the
    // others read the second one there (case list-two).
    let first = kind == Kind::Helper(Family::Bzip2);
    if first {
        cmd.arg("-").arg(&operand);
    } else {
        cmd.arg(&operand).arg("-");
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    operand.close_parent();
    let stdin = child.stdin.take().unwrap();
    let (piped, direct) = if first { (right, left) } else { (left, right) };
    // diff may drain its first operand before reading the second.
    // cmp can alternate between them. Neither pipe may block the other.
    let sent = thread::scope(|scope| -> io::Result<bool> {
        let other = thread::Builder::new().spawn_scoped(scope, move || direct.feed(stdin))?;
        let one = piped.feed(writer);
        let two = other
            .join()
            .map_err(|_| io::Error::other("decoder thread failed"))?;
        Ok(one && two)
    });
    let status = child.wait()?;
    drop(operand);
    Ok((sent?, code(status)))
}

fn compare(mut cmd: Command, name: &str, kind: Kind, files: &[OsString]) -> Result<u8, Refusal> {
    cmd.arg("--");
    let dash = OsStr::new("-");
    let (sent, status) = match files {
        [file] if file != "-" || kind != Kind::Helper(Family::Bzip2) => {
            let (compressed, plain) = kind.pair(file)?;
            compare_one(cmd, kind.open(&compressed)?, [dash, &plain])?
        }
        // As with diff - -, both operands denote the same stream.
        [left, right] if left == "-" && right == "-" => {
            compare_one(cmd, kind.open(left)?, [dash, dash])?
        }
        [left, right] => match (kind.operand(left)?, kind.operand(right)?) {
            (Operand::Stream(left), Operand::Stream(right)) => compare_two(cmd, kind, left, right)?,
            (Operand::Stream(left), Operand::Plain(right)) => {
                compare_one(cmd, left, [dash, right])?
            }
            (Operand::Plain(left), Operand::Stream(right)) => {
                compare_one(cmd, right, [left, dash])?
            }
            (Operand::Plain(left), Operand::Plain(right)) => {
                (true, code(cmd.args([left, right]).status()?))
            }
        },
        _ => {
            return Err(match kind {
                Kind::Gzip => Refusal::Reason("expected one or two files".into()),
                Kind::Helper(Family::Xz) => Refusal::Reason(
                    format!("Invalid number of operands; try '{name} --help' for help").into(),
                ),
                Kind::Helper(Family::Bzip2) => return usage(name),
            })
        }
    };
    Ok(if sent { status } else { 2 })
}

/// bzdiff 1.0.8 answers wrong operands on standard output.
fn usage(name: &str) -> Result<u8, Refusal> {
    let program = if name.ends_with("cmp") { "cmp" } else { "diff" };
    bu_diag::stdout(|out| writeln!(out, "Usage: {name} [{program}_options] file [file]"))?;
    Ok(1)
}

fn info(name: &str, text: std::fmt::Arguments<'_>) -> ExitCode {
    match bu_diag::stdout(|out| writeln!(out, "{text}")) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => bu_diag::Diagnostics(name).error(e, bu_diag::TROUBLE),
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("zdiff", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let cmp = name.ends_with("cmp");
    let kind = kind(name);
    let program = if cmp { "cmp" } else { "diff" };
    let mut args = argv.skip(1);
    let mut cmd = Command::new(program);
    let mut files = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--help" => {
                let pair = match kind {
                    Kind::Helper(Family::Xz) => "With one name, which needs a compression suffix, compare\nthe file and the plain file named without the suffix.",
                    _ => "With one name, compare the compressed copy\nand its plain file.",
                };
                return info(name, format_args!("Usage: {name} [OPTION]... FILE [FILE]\nCompare expanded input with {program}. {pair} Use -- to end option processing."));
            }
            b"--version" | b"-v" => {
                return info(
                    name,
                    format_args!("{}", bu_diag::version_line(name, version)),
                );
            }
            b"--" => {
                files.extend(args);
                break;
            }
            word if word.starts_with(b"-") && word != b"-" => {
                cmd.arg(&arg);
                if consumes_next(word, cmp) {
                    let Some(value) = args.next() else {
                        let _ = io::stderr().lock().write_all(
                            &[
                                name.as_bytes(),
                                b": ",
                                arg.as_bytes(),
                                b": option requires an argument\n",
                            ]
                            .concat(),
                        );
                        return 2.into();
                    };
                    cmd.arg(value);
                }
            }
            _ => files.push(arg),
        }
    }
    let (status, reason) = match compare(cmd, name, kind, &files) {
        Ok(status) => return status.into(),
        Err(Refusal::Reported) => return 2.into(),
        Err(Refusal::Reason(reason)) => (2, reason),
        Err(Refusal::Output(reason)) => (1, reason),
    };
    let line = [name.as_bytes(), b": ", reason.as_bytes(), b"\n"].concat();
    if status == 1 {
        if let Err(e) = bu_diag::stdout(|out| out.write_all(&line)) {
            return bu_diag::Diagnostics(name).error(e, bu_diag::TROUBLE);
        }
    } else {
        let _ = io::stderr().write_all(&line);
    }
    status.into()
}
