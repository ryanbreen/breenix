//! beep(1). A terminal bell has its own pitch and duration.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const HELP: &str = "Usage: beep [-f HZ] [-l MS] [-r COUNT] [-d MS | -D MS]\nRing the terminal bell once per tone. The terminal controls pitch.\n-D includes the final gap. -d adds gaps only between tones.";

fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut length, mut repeat, mut delay) = (200u32, 1u32, 100u32);
    let mut final_delay = false;
    let mut args = argv.skip(1);
    let mut out = io::stdout().lock();
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid tone argument");
    while let Some(arg) = args.next() {
        let s = arg.as_encoded_bytes();
        match s {
            b"--help" | b"-h" => return writeln!(out, "{HELP}"),
            b"-V" | b"-v" | b"--version" => {
                return writeln!(
                    out,
                    "{}",
                    bu_diag::version_line("beep", env!("CARGO_PKG_VERSION"))
                )
            }
            [b'-', k @ (b'f' | b'l' | b'r' | b'd' | b'D'), rest @ ..] => {
                let next;
                let v = if rest.is_empty() {
                    next = args.next().ok_or_else(invalid)?;
                    next.to_str()
                } else {
                    std::str::from_utf8(rest).ok()
                }
                .ok_or_else(invalid)?;
                if *k == b'f' {
                    let hz = v.parse::<f64>().map_err(|_| invalid())?;
                    if !(hz > 0. && hz < 20000.) {
                        return Err(invalid());
                    }
                } else {
                    let n = v.parse::<u32>().map_err(|_| invalid())?;
                    match k {
                        b'l' => length = n,
                        b'r' => repeat = n,
                        _ => {
                            delay = n;
                            final_delay = *k == b'D'
                        }
                    }
                }
            }
            _ => return Err(invalid()),
        }
    }
    for i in 0..repeat {
        out.write_all(b"\x07")?;
        out.flush()?;
        let gap = if final_delay || i + 1 < repeat {
            delay
        } else {
            0
        };
        bu_sys::wait_interval((u64::from(length) + u64::from(gap)) * 1_000_000)?;
    }
    Ok(())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("beep: {e}");
            if e.kind() == io::ErrorKind::InvalidInput {
                eprintln!("{HELP}");
            }
            ExitCode::FAILURE
        }
    }
}
