#![forbid(unsafe_code)]
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::{ffi::OsStrExt, fs::symlink};
use std::path::Path;
use std::process::ExitCode;

enum Pipe {
    Default,
    Ignore,
    Inherit,
}

type Entry = fn(std::vec::IntoIter<OsString>) -> ExitCode;
// Invoked name, family, startup disposition, and argv-aware entry.
type Command = (&'static str, &'static str, Pipe, Entry);
include!("../table.rs");

fn main() -> ExitCode {
    let mut argv: Vec<_> = std::env::args_os().collect();
    let Some(path) = argv.first() else {
        return usage();
    };
    let mut name = Path::new(path).file_name().unwrap_or(path);
    // A nested flock can execute the staged binary via this literal path.
    #[cfg(target_os = "linux")]
    let resolved = (path == "/proc/self/exe").then(std::env::current_exe);
    #[cfg(target_os = "linux")]
    if let Some(Ok(exe)) = &resolved {
        name = exe.file_name().unwrap_or(name);
    }

    // These private re-execs need the original argv[0]. btest copies itself
    // to supervisor and bt<PID><role> so process fixtures retain their comm.
    #[cfg(target_os = "breenix")]
    match name.as_bytes() {
        b"setconsole-holder" => name = OsStr::new("setconsole"),
        b"supervisor" | b"-supervisor" => name = OsStr::new("btest"),
        b"bu"
            if argv
                .get(1)
                .is_some_and(|s| s == "__pty-job" || s == "__vt-restore") =>
        {
            name = OsStr::new("btest");
        }
        worker if worker.starts_with(b"bt") && argv.get(1).is_some_and(|s| s == "__fixture") => {
            name = OsStr::new("btest");
        }
        _ => {}
    }
    if name == "bu" {
        argv.remove(0);
        let Some(command) = argv.first() else {
            return usage();
        };
        match command.as_bytes() {
            b"--list" if argv.len() == 1 => return report(list()),
            b"--version" if argv.len() == 1 => return report(version()),
            b"--install" => {
                return match &argv[1..] {
                    [dir] => report(install(dir, false)),
                    [dir, mode] if mode == "--symlink" => report(install(dir, false)),
                    [dir, mode] if mode == "--hardlink" => report(install(dir, true)),
                    _ => usage(),
                }
            }
            _ => name = command,
        }
    }
    let Some((_, _, pipe, entry)) = COMMANDS.iter().find(|(key, ..)| name == *key) else {
        let _ =
            io::stderr().write_all(&[b"bu: unknown command: ", name.as_bytes(), b"\n"].concat());
        return ExitCode::from(127);
    };
    // Keep later, option-dependent changes in the command (e.g. split).
    let result = match pipe {
        Pipe::Default => bu_sys::default_sigpipe(),
        Pipe::Ignore => bu_sys::ignore_sigpipe(),
        Pipe::Inherit => {
            bu_sys::restore_sigpipe();
            Ok(())
        }
    };
    if let Err(error) = result {
        return report(Err(error));
    }
    entry(argv.into_iter())
}

fn list() -> io::Result<()> {
    let mut out = io::stdout().lock();
    for (name, ..) in COMMANDS {
        writeln!(out, "{name}")?;
    }
    out.flush()
}

fn version() -> io::Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    writeln!(io::stdout(), "{}", bu_diag::version_line("bu", version))
}

fn install(dir: &OsStr, hard: bool) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let exe = if hard { exe.canonicalize()? } else { exe };
    let dir = Path::new(dir);
    fs::create_dir_all(dir)?;
    for (name, ..) in COMMANDS {
        let dest = dir.join(name);
        let result = if hard {
            fs::hard_link(&exe, &dest)
        } else {
            symlink(&exe, &dest)
        };
        result.map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
    }
    Ok(())
}

fn report(result: io::Result<()>) -> ExitCode {
    if let Err(error) = result {
        let _ = writeln!(io::stderr(), "bu: {error}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn usage() -> ExitCode {
    let _ = io::stderr().write_all(b"Usage: bu COMMAND [ARG...]\n       bu --list\n       bu --version\n       bu --install DIR [--symlink|--hardlink]\n");
    ExitCode::from(2)
}
