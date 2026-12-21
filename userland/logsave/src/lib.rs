//! Tee an input stream or a child process into a timestamped regular file.
#![forbid(unsafe_code)]
use bu_opt::Spec;
use bu_time::{Timestamp, Zone};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Error, Read, Result, Write},
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    process::{Command, ExitCode},
    time::{SystemTime, UNIX_EPOCH},
};

const HELP: &str = "Usage: logsave [-asv] LOG COMMAND [ARG ...]
Copy the command's output and errors to this terminal and LOG.
Use - as COMMAND to copy standard input.
  -a  append to LOG
  -s  omit bytes between control-A and control-B from LOG
  -v  include log headings on the terminal";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            let _ = writeln!(io::stderr(), "logsave: {e}");
            ExitCode::FAILURE
        }
    }
}

fn filtered(log: &mut impl Write, hidden: &mut bool, data: &[u8]) -> Result<()> {
    let mut start = 0;
    for (i, &byte) in data.iter().enumerate() {
        if byte == 1 || byte == 2 {
            if !*hidden {
                log.write_all(&data[start..i])?;
            }
            *hidden = byte == 1;
            start = i + 1;
        }
    }
    if !*hidden {
        log.write_all(&data[start..])?;
    }
    Ok(())
}

fn open_log(path: &OsStr, append: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).append(append);
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => (),
        Ok(_) => return Err(Error::other("expected a regular log file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            options.create_new(true);
        }
        Err(e) => return Err(e),
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::other("expected a regular log file"));
    }
    if !append {
        file.set_len(0)?;
    }
    Ok(file)
}

fn time(zone: &Zone) -> Result<String> {
    let sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(Error::other)?
        .as_secs();
    Timestamp::new(sec as i64, 0)
        .and_then(|ts| zone.format(ts, "%a %b %e %H:%M:%S %Y"))
        .map_err(|_| Error::other("cannot format time"))
}

fn run(args: &[OsString]) -> Result<u8> {
    let mut console = io::stdout().lock();
    if args.first().is_some_and(|s| s == "--help") {
        writeln!(console, "{HELP}")?;
        return Ok(0);
    }
    if args.first().is_some_and(|s| s == "--version") {
        writeln!(
            console,
            "{}",
            bu_diag::version_line("logsave", env!("CARGO_PKG_VERSION"))
        )?;
        return Ok(0);
    }
    let opts = [
        Spec::short_only("a", 'a'),
        Spec::short_only("s", 's'),
        Spec::short_only("v", 'v'),
    ];
    let p = bu_opt::parse_native(&opts, args, true, |_| false)
        .map_err(|_| Error::other("invalid option"))?;
    let has = |name| p.options.iter().any(|o| o.name == name);
    let [path, program, tail @ ..] = p.operands.as_slice() else {
        return Err(Error::other("expected a log file and a command"));
    };
    // A boot script can mount the destination as part of its work. Buffer
    // the stream until it exits if the parent directory is absent at launch.
    let mut pending = Vec::new();
    let mut file = match open_log(path, has("a")) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut log: &mut dyn Write = match &mut file {
        Some(f) => f,
        None => &mut pending,
    };
    let tz = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let mut header = b"Log of ".to_vec();
    if *program == "-" {
        header.extend(b"stdin");
    } else {
        header.extend(program.as_bytes());
        for arg in tail {
            header.push(b' ');
            header.extend(arg.as_bytes());
        }
    }
    writeln!(header, "\n{}\n", time(&tz)?)?;
    log.write_all(&header)?;
    if has("v") {
        console.write_all(&header)?;
    }
    let mut hidden = false;
    let mut copy = |stream: &mut dyn Read| -> Result<()> {
        let mut buf = [0; 8192];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            console.write_all(&buf[..n])?;
            console.flush()?;
            if has("s") {
                filtered(&mut log, &mut hidden, &buf[..n])?;
            } else {
                log.write_all(&buf[..n])?;
            }
        }
    };
    let status = if *program == "-" {
        copy(&mut io::stdin().lock())?;
        0
    } else {
        // One shared pipe preserves the order of writes on both descriptors.
        let (mut reader, writer) = io::pipe()?;
        let mut child = Command::new(program)
            .args(tail)
            .stdout(writer.try_clone()?)
            .stderr(writer)
            .spawn()?;
        let result = copy(&mut reader);
        drop(reader);
        let status = child.wait()?;
        result?;
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)) as u8
    };
    let footer = format!("\n{}\n----------------\n", time(&tz)?);
    log.write_all(footer.as_bytes())?;
    if has("v") {
        console.write_all(footer.as_bytes())?;
    }
    if file.is_none() {
        open_log(path, has("a"))?.write_all(&pending)?;
    }
    console.flush()?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppression_crosses_read_boundaries() -> io::Result<()> {
        let mut log = Vec::new();
        let mut hidden = false;
        filtered(&mut log, &mut hidden, b"\xff\0\x01progress")?;
        filtered(&mut log, &mut hidden, b"continues\x02\xfe\x01x\x02!")?;
        assert_eq!(log, b"\xff\0\xfe!");
        Ok(())
    }
}
