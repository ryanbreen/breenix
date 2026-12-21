//! halt(8), reboot(8), and poweroff(8) share the same supervisor protocol.
//! On hosts other than Breenix there is no supervisor to ask, so after the
//! options are parsed and the caller is checked, a request fails to connect
//! and the system keeps running.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq)]
enum Plan {
    Record(bool),
    Stop(&'static str, bool, bool),
}
/// An operand or an option the command does not take: print the usage.
#[derive(Debug, PartialEq)]
struct Usage;

fn plan(mut action: &'static str, flags: &[u8]) -> Result<Plan, Usage> {
    let (mut force, mut record, mut only) = (false, true, false);
    for word in flags.split(|&b| b == 0) {
        // `--` and `-` are operands here, which the command does not take.
        let Some(opts) = word
            .strip_prefix(b"-")
            .filter(|o| !o.is_empty() && *o != b"-")
        else {
            return Err(Usage);
        };
        for flag in opts {
            match flag {
                b'f' => force = true,
                b'p' => {
                    if action == "halt" {
                        action = "poweroff"
                    }
                }
                b'w' => only = true,
                b'd' | b'n' => record = false,
                _ => return Err(Usage),
            }
        }
    }
    Ok(if only {
        Plan::Record(record)
    } else {
        Plan::Stop(action, force, record)
    })
}

/// The help text. --help prints it on stdout; a usage error prints it on
/// stderr and exits 1, as the reference does with its own usage.
fn usage(name: &str) -> Vec<u8> {
    format!(
        "Usage: {name} [-fpwdn]\nAsk init to {name}. Use -f to skip orderly service stops, -p to power off on halt,\n-w to record only, -d to omit wtmp, or -n to omit user sync and wtmp.\n"
    )
    .into_bytes()
}

/// Writing a record or stopping the system requires root. A request that
/// only records and omits the record (`-w` with `-d` or `-n`) changes no state.
fn needs_root(plan: &Plan) -> bool {
    !matches!(plan, Plan::Record(false))
}

#[cfg(target_os = "breenix")]
fn kernel_check() -> io::Result<()> {
    let code = bu_sys::reboot_probe();
    Err(io::Error::other(if code == -1 {
        "permission denied".into()
    } else {
        format!("kernel check returned {code}")
    }))
}

/// halt, reboot or poweroff; `version` is the command's own.
pub fn run(name: &'static str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if args == ["--help"] {
        return bu_sys::finish(name, io::stdout().write_all(&usage(name)));
    }
    if args == ["--version"] {
        return bu_sys::finish(name, bu_diag::print_version(name, version));
    }
    #[cfg(target_os = "breenix")]
    if args == ["--kernel-check"] {
        return bu_sys::finish(name, kernel_check());
    }
    let flags = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>()
        .join(&0);
    // No arguments at all is a plain request, not an empty operand.
    let action = if args.is_empty() {
        Ok(Plan::Stop(name, false, true))
    } else {
        plan(name, &flags)
    };
    let action = match action {
        Ok(action) => action,
        Err(Usage) => {
            let _ = io::stderr().write_all(&usage(name));
            return ExitCode::FAILURE;
        }
    };
    if needs_root(&action) && bu_sys::user_ids().1 != 0 {
        return bu_sys::finish(name, Err(io::Error::other("must be superuser.")));
    }
    let result = match action {
        Plan::Record(false) => Ok(()),
        Plan::Record(true) => bu_initctl::records().shutdown(),
        Plan::Stop(action, force, record) => (|| {
            #[cfg(target_os = "breenix")]
            if !flags.contains(&b'n') {
                bu_sys::sync_storage()
            }
            let mut line = format!("shutdown {action}");
            if force {
                line.push_str(" force")
            }
            if !record {
                line.push_str(" no-wtmp")
            }
            bu_initctl::send(&line)?;
            writeln!(io::stdout(), "{name}: shutdown accepted")
        })(),
    };
    bu_sys::finish(name, result)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run("reboot", env!("CARGO_PKG_VERSION"), argv)
}
