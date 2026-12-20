//! GNU gzip zdiff(1) and zcmp(1). The child owns the comparison and
//! its output. Only the input side of each pipe belongs to this wrapper.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, Stdio},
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

fn feed(input: gzip::Input, output: impl Write) -> bool {
    match input.filter(output) {
        Ok(()) => true,
        Err(e) => e.kind() == io::ErrorKind::BrokenPipe,
    }
}

fn open(file: &OsStr) -> io::Result<gzip::Input> {
    gzip::Input::open(file).map_err(|(path, e)| {
        io::Error::other(format!(
            "cannot open {}: {}",
            bu_diag::input_name(path.as_os_str()),
            bu_diag::file_error(&e)
        ))
    })
}

fn compare(mut cmd: Command, files: &[OsString]) -> io::Result<u8> {
    cmd.arg("--").stdin(Stdio::piped());
    let success;
    let status = match files {
        [file] => {
            let (compressed, plain) = if let Some(base) = gzip::comparison_base(file) {
                (file.clone(), base)
            } else {
                let mut compressed = file.clone();
                compressed.push(".gz");
                (compressed, file.as_os_str())
            };
            let input = open(&compressed)?;
            let mut child = cmd.arg("-").arg(plain).spawn()?;
            success = feed(input, child.stdin.take().unwrap());
            child.wait()?
        }
        [left, right] if left == "-" && right == "-" => {
            // As with diff - -, both operands denote the same stream.
            let input = open(left)?;
            let mut child = cmd.args(files).spawn()?;
            success = feed(input, child.stdin.take().unwrap());
            child.wait()?
        }
        [left, right] => {
            let left = open(left)?;
            let right = open(right)?;
            // Close our copy before writing so early cmp exits unblock both writers.
            let (reader, writer) = io::pipe()?;
            let mut operand = bu_sys::inherit_pipe(reader)?;
            let mut child = cmd.arg(&operand).arg("-").spawn()?;
            operand.close_parent();
            let second = child.stdin.take().unwrap();
            // diff may drain its first operand before reading the second.
            // cmp can alternate between them. Neither pipe may block the other.
            let sent = thread::scope(|scope| -> io::Result<bool> {
                let other =
                    thread::Builder::new().spawn_scoped(scope, move || feed(right, second))?;
                let one = feed(left, writer);
                let two = other
                    .join()
                    .map_err(|_| io::Error::other("decoder thread failed"))?;
                Ok(one && two)
            });
            let status = child.wait()?;
            drop(operand);
            success = sent?;
            status
        }
        _ => return Err(io::Error::other("expected one or two files")),
    };
    Ok(if success {
        status.code().unwrap_or(2) as u8
    } else {
        2
    })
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
    let cmp = name == "zcmp";
    let program = if cmp { "cmp" } else { "diff" };
    let mut args = argv.skip(1);
    let mut cmd = Command::new(program);
    let mut files = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--help" => {
                return info(name, format_args!("Usage: {name} [OPTION]... FILE [FILE]\nCompare expanded input with {program}. With one name, compare the compressed copy\nand its plain file. Use -- to end option processing."));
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
    match compare(cmd, &files) {
        Ok(status) => status.into(),
        Err(e) => {
            eprintln!("{name}: {e}");
            2.into()
        }
    }
}
