//! ctrlaltdel(8): show or set what the Ctrl-Alt-Del combination does, through
//! /proc/sys/kernel/ctrl-alt-del (proc(5)) and reboot(2)'s
//! LINUX_REBOOT_CMD_CAD_ON and CAD_OFF (Breenix K61).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "ctrlaltdel";
const HELP: &str = "Usage: ctrlaltdel [hard|soft]
Show or set what the Ctrl-Alt-Del combination does.

  hard           restart the machine at once, without syncing the disks
  soft           send SIGINT to init (PID 1), which decides what to do
  -h, --help     show this help and exit
  -V, --version  show the version and exit

With no argument, show the current setting. Setting it needs privilege.
";
const SETTING: &str = "/proc/sys/kernel/ctrl-alt-del";

/// The kernel's switch.
pub trait Switch {
    /// Whether Ctrl-Alt-Del restarts at once.
    fn hard(&mut self) -> io::Result<bool>;
    fn set(&mut self, hard: bool) -> io::Result<()>;
}

struct Kernel;
impl Switch for Kernel {
    fn hard(&mut self) -> io::Result<bool> {
        bu_sys::procctl::ctrl_alt_del()
    }
    fn set(&mut self, hard: bool) -> io::Result<()> {
        bu_sys::procctl::set_ctrl_alt_del(hard)
    }
}

pub fn run(args: &[OsString], switch: &mut dyn Switch, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    if let Some(option) = parsed.options.first() {
        if option.name == "help" {
            let _ = out.write_all(HELP.as_bytes());
        } else {
            let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
        }
        return 0;
    }
    if let Err(reason) = result {
        let _ = writeln!(
            err,
            "{NAME}: {}\nTry '{NAME} --help' for more information.",
            reason.to_string_lossy()
        );
        return 1;
    }
    // The reference reads its first argument as given, so "--" is not an
    // end of options here, and later arguments are ignored.
    let Some(first) = args.first() else {
        return match switch.hard() {
            Ok(hard) => {
                let _ = writeln!(out, "{}", if hard { "hard" } else { "soft" });
                0
            }
            Err(e) => {
                let _ = writeln!(err, "{NAME}: cannot read {SETTING}: {}", bu_diag::file_error(&e));
                1
            }
        };
    };
    let hard = match first.as_encoded_bytes() {
        b"hard" => true,
        b"soft" => false,
        _ => {
            let _ = writeln!(err, "{NAME}: unknown argument: {}", first.to_string_lossy());
            return 1;
        }
    };
    match switch.set(hard) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: reboot: {}", bu_diag::file_error(&e));
            1
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut Kernel, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
