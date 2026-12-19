//! halt(8), reboot(8), and poweroff(8) share the same supervisor protocol.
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
fn plan(mut action: &'static str, flags: &[u8]) -> io::Result<Plan> {
    let (mut force, mut record, mut only) = (false, true, false);
    for word in flags.split(|&b| b == 0) {
        if word.is_empty() {
            continue;
        }
        let Some(opts) = word.strip_prefix(b"-").filter(|o| !o.is_empty()) else {
            return Err(io::Error::other("unexpected operand"));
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
                _ => return Err(io::Error::other("invalid option")),
            }
        }
    }
    Ok(if only {
        Plan::Record(record)
    } else {
        Plan::Stop(action, force, record)
    })
}

#[cfg(target_os = "breenix")]
fn kernel_check() -> io::Result<()> {
    #[cfg(target_arch = "x86_64")]
    let number = 169;
    #[cfg(target_arch = "aarch64")]
    let number = 142;
    // SAFETY: invalid magic words make this a privilege probe only. No
    // pointer is passed, and the kernel validates privilege before magic.
    let code = unsafe { libbreenix::syscall::raw::syscall3(number, 0, 0, 0) } as i64;
    Err(io::Error::other(if code == -1 {
        "permission denied".into()
    } else {
        format!("kernel check returned {code}")
    }))
}

pub fn run(name: &'static str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if args == ["--help"] {
        return bu_sys::finish(name,writeln!(io::stdout(),"Usage: {name} [-fpwdn]\nAsk init to {name}. Use -f to skip orderly service stops, -p to power off on halt,\n-w to record only, -d to omit wtmp, or -n to omit user sync and wtmp."));
    }
    #[cfg(target_os = "breenix")]
    if args == ["--kernel-check"] {
        return bu_sys::finish(name, kernel_check());
    }
    if args.iter().any(|a| a.is_empty()) {
        return bu_sys::finish(name, Err(io::Error::other("unexpected operand")));
    }
    let flags = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>()
        .join(&0);
    let result = plan(name, &flags).and_then(|action| match action {
        Plan::Record(false) => Ok(()),
        Plan::Record(true) if bu_sys::user_ids().1 != 0 => {
            Err(io::Error::other("permission denied"))
        }
        Plan::Record(true) => init::records().shutdown(),
        Plan::Stop(action, force, record) => {
            #[cfg(target_os = "breenix")]
            if !flags.contains(&b'n') && bu_sys::user_ids().1 == 0 {
                bu_sys::sync_storage()
            }
            let mut line = format!("shutdown {action}");
            if force {
                line.push_str(" force")
            }
            if !record {
                line.push_str(" no-wtmp")
            }
            init::send(&line)?;
            writeln!(io::stdout(), "{name}: shutdown accepted")
        }
    });
    bu_sys::finish(name, result)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run("reboot", argv)
}
