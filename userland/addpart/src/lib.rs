//! addpart(8): tell the kernel that a disk has a partition, with BLKPG's add
//! request (Breenix need K42). Breenix takes the request from root on a
//! whole-disk node and refuses a number or range already taken (EBUSY). The
//! disk itself is not written. Messages follow util-linux 2.41.6's addpart
//! as observed in the pinned Fedora capture image.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_sys::storage::{self, Partition};
use std::{ffi::OsString, fs::File, process::ExitCode};

const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: addpart DISK NUMBER START LENGTH
Tell the kernel that DISK has partition NUMBER, START sectors in and
LENGTH sectors long (512-byte sectors). The disk is not written.
  -h, --help     show this help and exit
  -V, --version  show the version and exit
";

/// A count argument, or the reference's complaint about it.
pub fn number(text: &OsString, what: &str) -> Result<i64, String> {
    text.to_str()
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| format!("invalid {what} argument: '{}'", text.to_string_lossy()))
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("addpart");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    // The first of -h and -V answers alone.
    if let Some(o) = parsed.options.first() {
        return match o.name {
            "help" => diag.help(HELP, 0),
            _ => diag.version(env!("CARGO_PKG_VERSION"), 0),
        };
    }
    let [disk, part, start, length] = parsed.operands[..] else {
        return diag.usage("not enough arguments", 1);
    };
    let file = match File::open(disk) {
        Ok(f) => f,
        Err(e) => {
            return diag.error(
                format_args!("cannot open {}: {}", disk.to_string_lossy(), bu_diag::file_error(&e)),
                1,
            )
        }
    };
    let values = number(&part.into(), "partition number").and_then(|n| {
        Ok((n, number(&start.into(), "start")?, number(&length.into(), "length")?))
    });
    let (part, start, length) = match values {
        Ok(v) => v,
        Err(why) => return diag.error(why, 1),
    };
    let (Ok(part), Some(start), Some(length)) =
        (i32::try_from(part), start.checked_mul(512), length.checked_mul(512))
    else {
        return diag.error("failed to add partition: Numerical result out of range", 1);
    };
    match storage::partition(&file, Partition::Add, part, start, length) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => diag.error(format_args!("failed to add partition: {}", bu_diag::file_error(&e)), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        assert_eq!(number(&"2048".into(), "start"), Ok(2048));
        assert_eq!(
            number(&"y".into(), "start"),
            Err("invalid start argument: 'y'".into())
        );
    }
}
