#![forbid(unsafe_code)]
use bu_opt::{Arg::Flag, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_utmp::cli::command(
        "users",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::new("help", None, Flag),
            Spec::new("version", None, Flag),
        ],
        "[FILE]\nList active login names in sorted order, once per session.",
        |p| {
            if p.operands.len() > 1 {
                return Err(bu_utmp::cli::extra());
            }
            let mut names: Vec<_> = bu_utmp::current(p.operands.first().copied())?
                .into_iter()
                .filter(bu_utmp::Record::active)
                .map(|r| r.user)
                .collect();
            names.sort_unstable();
            if !names.is_empty() {
                let mut data = names.join(&b' ');
                data.push(b'\n');
                io::stdout().write_all(&data)?;
            }
            Ok(())
        },
    )
}
