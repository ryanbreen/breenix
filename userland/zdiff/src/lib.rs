//! GNU gzip zdiff(1) and zcmp(1). The child owns the comparison and
//! its output. Only the input side of each pipe belongs to this wrapper.
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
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

fn feed(file: &OsStr, output: impl io::Write) -> bool {
    match gzip::filter(file, output) {
        Ok(()) => true,
        Err(e) => e.kind() == io::ErrorKind::BrokenPipe,
    }
}

fn compare(mut cmd: Command, files: &[OsString]) -> io::Result<u8> {
    cmd.arg("--").stdin(Stdio::piped());
    let success;
    let status = match files {
        [file] => {
            // Both spellings select the same pair, in the operand order
            // observed for the .gz spelling (suite case pair).
            let (compressed, plain) = if let Some(base) = file.as_bytes().strip_suffix(b".gz") {
                (file.clone(), OsStr::from_bytes(base))
            } else {
                let mut compressed = file.clone();
                compressed.push(".gz");
                (compressed, file.as_os_str())
            };
            let mut child = cmd.arg("-").arg(plain).spawn()?;
            success = feed(&compressed, child.stdin.take().unwrap());
            child.wait()?
        }
        [left, right] if left == "-" && right == "-" => {
            // As with diff - -, both operands denote the same stream.
            let mut child = cmd.args(files).spawn()?;
            success = feed(left, child.stdin.take().unwrap());
            child.wait()?
        }
        [left, right] => {
            // proc_pid_fd(5). Inherit just the second reader. Close our
            // copy before writing so early cmp exits unblock both writers.
            let (reader, writer) = io::pipe()?;
            let fd = reader.as_raw_fd();
            bu_sys::launch::inherit(fd, false)?;
            let mut child = cmd.arg("-").arg(format!("/proc/self/fd/{fd}")).spawn()?;
            drop(reader);
            let first = child.stdin.take().unwrap();
            // diff may drain its first operand before reading the second.
            // cmp can alternate between them. Neither pipe may block the other.
            let sent = thread::scope(|scope| -> io::Result<bool> {
                let other =
                    thread::Builder::new().spawn_scoped(scope, move || feed(right, writer))?;
                let one = feed(left, first);
                let two = other
                    .join()
                    .map_err(|_| io::Error::other("decoder thread failed"))?;
                Ok(one && two)
            });
            let status = child.wait()?;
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

pub fn run(name: &str) -> ExitCode {
    let cmp = name == "zcmp";
    let program = if cmp { "cmp" } else { "diff" };
    let mut args = env::args_os().skip(1);
    let mut cmd = Command::new(program);
    let mut files = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--help" => {
                println!("Usage: {name} [OPTION]... FILE [FILE]\nCompare expanded input with {program}. With one name, compare the .gz copy\nand its plain file. Use -- to end option processing.");
                return ExitCode::SUCCESS;
            }
            b"--version" | b"-v" => {
                println!("{name} (Breenix) {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            b"--" => {
                files.extend(args);
                break;
            }
            word if word.starts_with(b"-") && word != b"-" => {
                cmd.arg(&arg);
                if consumes_next(word, cmp) {
                    let Some(value) = args.next() else {
                        eprintln!(
                            "{name}: {}: option requires an argument",
                            arg.to_string_lossy()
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
