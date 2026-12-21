//! RFC 868, TCP TIME service.
#![forbid(unsafe_code)]
use bu_time::{Timestamp, Zone};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
    time::Duration,
};
fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut print = true;
    let mut set = true;
    let mut port = 37;
    let mut host = None;
    let usage = || io::Error::other("usage: rdate [-ps] [-o port] host");
    while let Some(arg) = args.next() {
        match arg.as_encoded_bytes() {
            b"--version" => {
                return writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("rdate", env!("CARGO_PKG_VERSION"))
                )
            }
            b"--help" => {
                println!("Usage: rdate [-ps] [-o PORT] HOST\nRead the remote clock over TCP. Use -p to leave the clock unchanged, -s for silence, and -o to select a service port.");
                return Ok(());
            }
            b"-o" => {
                port = args
                    .next()
                    .and_then(|v| v.to_str()?.parse().ok())
                    .ok_or_else(usage)?
            }
            b if b.starts_with(b"-") => {
                for ch in &b[1..] {
                    match ch {
                        b'p' => set = false,
                        b's' => print = false,
                        _ => return Err(usage()),
                    }
                }
            }
            _ if host.is_none() => host = Some(arg),
            _ => return Err(usage()),
        }
    }
    let addresses = bu_inet::endpoints(host.ok_or_else(usage)?.as_encoded_bytes(), port)?;
    let mut bytes = [0; 4];
    bu_inet::try_addresses(&addresses, |addr| {
        bu_inet::connect(addr, Some(Duration::from_secs(5))).map_err(refused)
    })?
    .read_exact(&mut bytes)?;
    let seconds = i64::from(u32::from_be_bytes(bytes)) - 2_208_988_800;
    if set {
        bu_sys::set_clock_time(
            0,
            &bu_sys::Timespec {
                tv_sec: seconds,
                tv_nsec: 0,
            },
        )?
    }
    if print {
        let time = Timestamp::new(seconds, 0).map_err(|_| usage())?;
        let tz = std::env::var_os("TZ");
        let name = tz
            .as_ref()
            .map(|v| v.to_str().ok_or_else(usage))
            .transpose()?;
        let formatted = Zone::load(name)
            .and_then(|z| z.format(time, "%a %b %e %T %Z %Y"))
            .map_err(|_| io::Error::other("invalid time zone"))?;
        println!("{formatted}")
    }
    Ok(())
}
/// Word a refused connect as the reference does; other errors are unchanged.
fn refused(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => io::Error::new(
            e.kind(),
            format!("Could not connect socket: {}", bu_inet::reason(&e)),
        ),
        _ => e,
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv.skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rdate: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests {
    use super::refused;
    use std::io;

    #[test]
    fn only_a_refused_connect_is_reworded() {
        let e = refused(io::ErrorKind::ConnectionRefused.into());
        assert_eq!(
            e.to_string(),
            "Could not connect socket: Connection refused"
        );
        let timeout = io::Error::from(io::ErrorKind::TimedOut);
        let text = timeout.to_string();
        assert_eq!(refused(timeout).to_string(), text);
    }
}
