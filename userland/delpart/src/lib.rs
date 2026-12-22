//! delpart(8): tell the kernel to forget a disk's partition, with BLKPG's
//! delete request (Breenix need K42). Breenix takes the request from root on
//! a whole-disk node, refuses a mounted or busy partition (EBUSY), and
//! answers ENXIO for a number it does not have. The disk itself is not
//! written. Messages follow util-linux 2.41.6's delpart as observed in the
//! pinned Fedora capture image.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_sys::storage::{self, Partition};
use std::{ffi::OsString, fs::File, process::ExitCode};

const OPTIONS: &[Spec] = &[
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: delpart DISK NUMBER
Tell the kernel to forget partition NUMBER of DISK. The disk is not
written, and a partition in use is refused.
  -h, --help     show this help and exit
  -V, --version  show the version and exit
";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("delpart");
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
    let [disk, part] = parsed.operands[..] else {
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
    let Some(part) = part.to_str().and_then(|s| s.parse::<i32>().ok()) else {
        return diag.error(
            format_args!("invalid partition number argument: '{}'", part.to_string_lossy()),
            1,
        );
    };
    match storage::partition(&file, Partition::Delete, part, 0, 0) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => diag.error(
            format_args!("failed to remove partition: {}", bu_diag::file_error(&e)),
            1,
        ),
    }
}
