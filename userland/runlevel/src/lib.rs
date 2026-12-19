//! sysvinit runlevel(8). RUN_LVL stores the two level characters in ut_pid.
use bu_opt::{Arg::Flag, Spec};
use bu_utmp as db;
use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    process::ExitCode,
};

#[cfg(test)]
mod tests;

fn fallback(bytes: &[u8]) -> Option<[u8; 2]> {
    let mut levels = bytes.iter().copied().filter(|c| !c.is_ascii_whitespace());
    let pair = [levels.next()?, levels.next()?];
    (levels.next().is_none() && pair.iter().all(u8::is_ascii_alphanumeric)).then_some(pair)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut status = ExitCode::SUCCESS;
    let result = db::cli::command(
        "runlevel",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::new("help", None, Flag),
            Spec::new("version", None, Flag),
        ],
        "[utmp]\nPrint the previous and current run levels. N means there was no earlier level.",
        |args| {
            if args.operands.len() > 1 {
                return Err(db::cli::extra());
            }
            let file = args.operands.first().copied();
            let levels = db::current(file)
                .ok()
                .and_then(|records| records.into_iter().find(|r| r.kind == db::RUN_LEVEL))
                .map(|r| [(r.pid >> 8) as u8, r.pid as u8])
                .or_else(|| {
                    if file.is_some() {
                        return None;
                    }
                    fallback(&fs::read("/var/run/runlevel").ok()?)
                });
            match levels {
                Some([previous, current]) => bu_sys::Stdout.write_all(&[
                    if previous == 0 { b'N' } else { previous },
                    b' ',
                    current,
                    b'\n',
                ]),
                None => {
                    status = ExitCode::FAILURE;
                    writeln!(io::stdout(), "unknown")
                }
            }
        },
    );
    if result == ExitCode::SUCCESS {
        status
    } else {
        result
    }
}
