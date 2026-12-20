//! GNU inetutils ftpd(8). The server is installed without a listener.
#![forbid(unsafe_code)]

#[cfg(target_os = "breenix")]
mod login;
#[cfg(test)]
mod tests;
#[cfg(any(target_os = "breenix", test))]
mod transfer;

use bu_opt::{Arg, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: ftpd [-DAl]
Serve one FTP connection from standard input. FTP sends passwords in clear text.
  -D, --daemon          run independently on the FTP service port
  -A, --anonymous-only  accept only the anonymous account in its own root
  -l, --logging         log sessions to syslog, twice to include file operations
  -?, --help            display this help
  -V, --version         display the version
Command lines are limited to 4096 bytes including CRLF.";
const SPECS: &[Spec] = &[
    Spec::new("daemon", Some('D'), Arg::Flag),
    Spec::new("anonymous-only", Some('A'), Arg::Flag),
    Spec::new("logging", Some('l'), Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

#[cfg(target_os = "breenix")]
#[derive(Default, Clone, Copy)]
struct Options {
    daemon: bool,
    anonymous_only: bool,
    logging: usize,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("ftpd");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(SPECS, &args) {
        Ok(p) => p,
        Err(error) => {
            let _ = io::stderr().write_all(
                &[
                    b"ftpd: ".as_slice(),
                    error.as_bytes(),
                    b"\nTry 'ftpd --help' or 'ftpd --usage' for more information.\n",
                ]
                .concat(),
            );
            return 64.into();
        }
    };
    #[cfg(target_os = "breenix")]
    let mut opts = Options::default();
    for option in parsed.options {
        match option.name {
            #[cfg(not(target_os = "breenix"))]
            "daemon" | "anonymous-only" | "logging" => (),
            #[cfg(target_os = "breenix")]
            "daemon" => opts.daemon = true,
            #[cfg(target_os = "breenix")]
            "anonymous-only" => opts.anonymous_only = true,
            #[cfg(target_os = "breenix")]
            "logging" => opts.logging += 1,
            "help" => return diag.report_help(HELP, 0),
            "usage" => return diag.report_help("Usage: ftpd [-DAl]", 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if !parsed.operands.is_empty() {
        return diag.usage("Too many arguments", 64);
    }
    #[cfg(target_os = "breenix")]
    return diag.finish(login::run(opts), 0);
    #[cfg(not(target_os = "breenix"))]
    diag.error("FTP login requires Breenix", 1)
}

#[cfg(any(target_os = "breenix", test))]
fn accept_session(
    listener: std::net::TcpListener,
    mut fork: impl FnMut() -> io::Result<bu_sys::shell::Fork>,
    mut reap: impl FnMut(bool) -> io::Result<Option<i32>>,
) -> io::Result<std::net::TcpStream> {
    use bu_sys::shell::Fork;
    use std::{thread::sleep, time::Duration};
    const LIMIT: usize = 32;
    let mut sessions = Vec::with_capacity(LIMIT);
    loop {
        let (mut stream, peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                sleep(Duration::from_millis(100));
                continue;
            }
        };
        while !sessions.is_empty() {
            match reap(false) {
                Ok(Some(pid)) => sessions.retain(|&(child, _)| child != pid),
                Ok(None) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        // RFC 959 §5.4. Never wait for a login slot or for a slow reader.
        if sessions.len() >= LIMIT
            || sessions.iter().filter(|&&(_, ip)| ip == peer.ip()).count() >= 8
        {
            if stream.set_nonblocking(true).is_ok() {
                let _ = stream.write_all(b"421 Too many sessions\r\n");
            }
            continue;
        }
        match fork() {
            Ok(Fork::Child) => return Ok(stream),
            Ok(Fork::Parent(pid)) => sessions.push((pid, peer.ip())),
            Err(_) => sleep(Duration::from_millis(100)),
        }
    }
}
