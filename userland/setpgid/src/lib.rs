//! setpgid(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::os::fd::AsRawFd;
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "setpgid";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("foreground", Some('f'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        true,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: setpgid [-f] PROGRAM [ARG]...\nBecome a process group leader before executing PROGRAM.\nWith -f or --foreground, also give the group control of the controlling terminal when present.\n-f,--foreground\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }
    if p.operands.is_empty() {
        fail("no command specified")
    }
    // A session leader already leads its own group. setpgid(2) would
    // reject even a request for that same group with EPERM.
    if bu_sys::shell::own_group() != std::process::id() as i32 {
        bu_sys::shell::set_group(0, 0)
            .unwrap_or_else(|e| fail(format!("setpgid failed: {}", bu_run::file_error(&e))));
    }
    if p.options.iter().any(|o| o.name == "foreground") {
        match std::fs::File::open("/dev/tty") {
            Ok(tty) => bu_sys::shell::give_terminal(tty.as_raw_fd(), bu_sys::shell::own_group())
                .unwrap_or_else(|e| fail(bu_run::file_error(&e))),
            Err(e) if e.raw_os_error() == Some(6) || e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => fail(bu_run::file_error(&e)),
        }
    }
    bu_run::exec(NAME, bu_run::command(NAME, &p.operands))
}
