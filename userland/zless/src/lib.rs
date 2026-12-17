//! gzip zless(1) and zmore(1). The less preprocessor receives the name
//! as a quoted positional parameter, never as part of a shell command.
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, process::CommandExt},
    process::{Command, ExitCode, Stdio},
};

fn page(name: &str) -> io::Result<u8> {
    let more = name == "zmore";
    let mut args = env::args_os().skip(1).peekable();
    if let Some(arg) = args.peek() {
        if arg == "--help" {
            println!("Usage: {name} [OPTION]... [FILE]...\nPage plain or compressed text. Put pager options before file names.\nUse -- before a name beginning with a dash.");
            return Ok(0);
        }
        if arg == "--version" {
            println!("{name} (Breenix) {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
    }
    let program = if more {
        env::var_os("PAGER")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "more".into())
    } else {
        OsString::from("less")
    };
    let mut cmd = Command::new(program);
    cmd.env("LESSOPEN", "|gzip -cdfq -- %s");
    if !more {
        cmd.env("LESSMETACHARS", " \t\n;*?\"()<>[|&^\x60#\\$%=~");
        return Err(cmd.args(args).exec());
    }

    // Breenix more, like more(1), does not run LESSOPEN. Feed its stdin
    // directly so the installed pager works without changing ordinary more.
    while let Some(arg) = args.peek() {
        let word = arg.as_bytes();
        if word == b"--" {
            args.next();
            break;
        }
        if word == b"-" || !matches!(word.first(), Some(b'-' | b'+')) {
            break;
        }
        let number = word == b"--lines" || (!word.starts_with(b"--") && word.ends_with(b"n"));
        cmd.arg(args.next().unwrap());
        if number {
            cmd.arg(
                args.next()
                    .ok_or_else(|| io::Error::other("missing line count"))?,
            );
        }
    }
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
        if let Err(e) = gzip::filter(file, &mut stream) {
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

pub fn run(name: &str) -> ExitCode {
    match page(name) {
        Ok(code) => code.into(),
        Err(e) => {
            eprintln!("{name}: {e}");
            1.into()
        }
    }
}
