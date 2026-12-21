use std::{ffi::OsString, os::unix::ffi::OsStrExt, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut files = vec![];
    let mut actual = false;
    let mut options = true;
    let mut touch = false;
    for arg in argv.skip(1) {
        match arg.as_bytes() {
            b"--" if options => options = false,
            b"--version" | b"-V" | b"-v" if options => {
                println!("ranlib (Wonderland) {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            b"--help" | b"-h" | b"-H" if options => {
                println!("Usage: ranlib [-D|-U] [-t] ARCHIVE ...\nRebuild archive indexes with deterministic (-D) or current (-U) metadata.\nUse -t to update the index date.");
                return ExitCode::SUCCESS;
            }
            s if options && s.starts_with(b"-") => {
                for f in &s[1..] {
                    match f {
                        b'D' => actual = false,
                        b'U' => actual = true,
                        b't' => touch = true,
                        _ => {
                            eprintln!("ranlib: unknown option");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
            _ => files.push(arg),
        }
    }
    if files.is_empty() {
        eprintln!("ranlib: missing archive");
        return ExitCode::FAILURE;
    }
    let mut result = ExitCode::SUCCESS;
    for file in files {
        if touch {
            if let Err(e) = stamp(&file, actual) {
                eprintln!("ranlib: {e}");
                result = ExitCode::FAILURE;
            }
        } else {
            let arg = if actual { "sU" } else { "sD" };
            let path = if file.as_bytes().starts_with(b"-") {
                std::path::Path::new(".").join(file).into_os_string()
            } else {
                file
            };
            if bu_ar::run(env!("CARGO_PKG_VERSION"), [arg.into(), path]) != ExitCode::SUCCESS {
                result = ExitCode::FAILURE
            }
        }
    }
    result
}
fn stamp(path: &OsString, actual: bool) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut hdr = [0; 68];
    f.read_exact(&mut hdr)?;
    if !matches!(&hdr[..8], b"!<arch>\n" | b"!<thin>\n")
        || !matches!(&hdr[8..24], b"/               " | b"/SYM64/         ")
        || &hdr[66..] != b"`\n"
    {
        return Err(std::io::Error::other("archive has no index"));
    }
    let time = if actual {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    } else {
        0
    };
    f.seek(SeekFrom::Start(24))?;
    write!(f, "{time:<12}")
}
