use super::{line, Session};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
};

fn copy(mut input: impl Read, mut out: impl Write, binary: bool, upload: bool) -> io::Result<u64> {
    let bytes = if binary {
        io::copy(&mut input, &mut out)?
    } else {
        bu_ftp::ascii(input, &mut out, upload)?
    };
    out.flush()?;
    Ok(bytes)
}

fn report(start: std::time::Instant, bytes: u64, direction: &str) {
    let seconds = start.elapsed().as_secs_f64().max(0.000001);
    let rate = bytes as f64 / 1024.0 / seconds;
    println!("{bytes} bytes {direction} in {seconds:.6} seconds ({rate:.4} kbytes/s)");
}

pub fn get(ftp: &mut Session, remote: &[u8], local: &[u8], multiple: bool) -> io::Result<()> {
    let binary = ftp.binary;
    let start = std::time::Instant::now();
    let bytes = ftp.transfer(b"RETR", Some(remote), |socket| {
        if local == b"-" && !multiple {
            return copy(socket, io::stdout().lock(), binary, false);
        }
        let path = OsStr::from_bytes(local);
        // Inspect the opened file before truncating a server-selected name.
        let file = if multiple {
            let file = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32)
                .open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(io::Error::other("unsafe mget destination"));
            }
            file.set_len(0)?;
            file
        } else {
            File::create(path)?
        };
        copy(socket, file, binary, false)
    })?;
    if ftp.verbose {
        report(start, bytes, "received");
    }
    Ok(())
}
pub fn put(ftp: &mut Session, local: &[u8], remote: &[u8]) -> io::Result<()> {
    let binary = ftp.binary;
    let file = if local == b"-" {
        None
    } else {
        let file = File::open(OsStr::from_bytes(local))?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("not a plain file"));
        }
        Some(file)
    };
    let start = std::time::Instant::now();
    let bytes = ftp.transfer(b"STOR", Some(remote), |socket| match file {
        Some(file) => copy(file, socket, binary, true),
        None => copy(io::stdin().lock(), socket, binary, true),
    })?;
    if ftp.verbose {
        report(start, bytes, "sent");
    }
    Ok(())
}

fn listing(
    ftp: &mut Session,
    verb: &[u8],
    path: Option<&[u8]>,
    action: impl FnOnce(std::net::TcpStream) -> io::Result<u64>,
) -> io::Result<()> {
    let binary = ftp.binary;
    if binary {
        ftp.set_type(false)?;
    }
    let result = ftp.transfer(verb, path, action);
    if binary {
        ftp.set_type(true)?;
    }
    result.map(|_| ())
}
pub fn list(ftp: &mut Session, path: Option<&[u8]>, local: Option<&[u8]>) -> io::Result<()> {
    listing(ftp, b"LIST", path, |s| match local {
        None | Some(b"-") => bu_ftp::ascii(s, io::stdout().lock(), false),
        Some(name) => bu_ftp::ascii(s, File::create(OsStr::from_bytes(name))?, false),
    })
}

pub fn mget(ftp: &mut Session, pattern: &[u8], glob: bool, prompt: bool) -> io::Result<()> {
    // Finish the name transfer before issuing RETR on the same session.
    let mut names = Vec::new();
    if glob {
        listing(ftp, b"NLST", Some(pattern), |s| {
            bu_ftp::ascii(s.take(1048577), &mut names, false)
        })?;
        if names.len() > 1048576 {
            return Err(io::Error::other("name list exceeds 1 MiB"));
        }
    } else {
        names.extend(pattern);
    }
    for name in names.split(|b| *b == 10).filter(|n| !n.is_empty()) {
        let local = name.rsplit(|b| *b == b'/').next().unwrap();
        if matches!(local, b"." | b".." | b"") || name.len() > 4096 {
            return Err(io::Error::other("invalid remote name"));
        }
        if prompt {
            let prompt = [b"mget ".as_slice(), name, b"? "].concat();
            let Some(answer) = line(&prompt)? else {
                return Ok(());
            };
            if answer.starts_with(b"n") || answer.starts_with(b"N") {
                continue;
            }
        }
        get(ftp, name, local, true)?;
    }
    Ok(())
}
