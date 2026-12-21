//! fixtured: serve a fixture directory over HTTP, FTP, TFTP, telnet, DNS,
//! whois, and raw TCP, answering the same way on each run. The protocols
//! come from their RFCs; see bu_fixture::fixture for the fixture format.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::Write,
    net::{IpAddr, Ipv4Addr},
    path::Path,
    process::ExitCode,
};

const NAME: &str = "fixtured";
const HELP: &str = "\
Usage: fixtured [OPTION]... DIRECTORY
Serve the fixture in DIRECTORY/fixture.tsv until killed.

  -l, --listen=ADDRESS  bind every service on ADDRESS (default: loopback)
  -c, --check           read the fixture, list its services, and exit
      --help            display this help and exit
      --version         output version information and exit

Each service row names a protocol (http, ftp, tftp, telnet, dns, whois, nc),
a port, and what it answers. Once every socket is bound, fixtured prints one
line per socket, then 'ready'. The one connection it opens is active-mode
FTP data, to the address its control connection came from; PORT or EPRT
naming any other address gets reply 501.
";

pub fn main(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics(NAME);
    let args: Vec<OsString> = args.into_iter().skip(1).collect();
    let specs = [
        Spec::new("listen", Some('l'), Required),
        Spec::new("check", Some('c'), Flag),
        Spec::new("help", None, Flag),
        Spec::new("version", None, Flag),
    ];
    let parsed = match bu_opt::getopt_long(&specs, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 2),
    };
    let mut address = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut check = false;
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "check" => check = true,
            _ => {
                let value = opt.value.unwrap_or_default();
                match value.to_str().and_then(|s| s.parse().ok()) {
                    Some(ip) => address = ip,
                    None => {
                        return diag.usage(
                            format_args!(
                                "invalid address '{}'",
                                bu_diag::option_value(value)
                            ),
                            2,
                        )
                    }
                }
            }
        }
    }
    let [dir] = parsed.operands.as_slice() else {
        return diag.usage(
            if parsed.operands.is_empty() {
                "missing fixture directory"
            } else {
                "extra operand"
            },
            2,
        );
    };
    let fixture = match bu_fixture::fixture::Fixture::load(Path::new(dir)) {
        Ok(fixture) => fixture,
        Err(e) => {
            return diag.error(
                format_args!("{}: {}", bu_diag::input_name(dir), bu_diag::file_error(&e)),
                1,
            )
        }
    };
    if check {
        return diag.help(&fixture.describe(), 0);
    }
    let running = match bu_fixture::fixture::start(fixture, address) {
        Ok(running) => running,
        Err(e) => return diag.error(e, 1),
    };
    let mut report = String::new();
    for (name, at) in &running.bound {
        report.push_str(&format!("{name}\t{at}\n"));
    }
    report.push_str("ready\n");
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_all(report.as_bytes()).and_then(|()| out.flush()) {
        return diag.error(e, 1);
    }
    drop(out);
    loop {
        std::thread::park();
    }
}
