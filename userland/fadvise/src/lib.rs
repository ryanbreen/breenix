//! fadvise(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::os::fd::AsRawFd;
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "fadvise";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
fn byte_count(value: &str) -> Option<i64> {
    let value = value.strip_prefix('+').unwrap_or(value);
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (digits, suffix) = value.split_at(end);
    let count = digits.parse::<i64>().ok()?;
    if suffix.is_empty() {
        return Some(count);
    }
    let mut unit = suffix.chars();
    let power = "KMGTPEZY".find(unit.next()?.to_ascii_uppercase())? + 1;
    let base: i64 = match unit.as_str() {
        "" | "iB" => 1024,
        "B" => 1000,
        _ => return None,
    };
    count.checked_mul(base.checked_pow(power as u32)?)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("fd", Some('d'), Required),
            Spec::new("advice", Some('a'), Required),
            Spec::new("offset", Some('o'), Required),
            Spec::new("length", Some('l'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: fadvise [-a ADVICE] [-o OFFSET] [-l LENGTH] FILE | -d FD\nPass normal, random, sequential, willneeded, dontneed (the default), or noreuse to the kernel.\nOffsets and lengths accept byte counts with suffixes such as K, KiB, and KB.\nA zero length extends through the end of the file.\nUse -d for an inherited descriptor.\n-d ARG,--fd ARG\n-a ARG,--advice ARG\n-o ARG,--offset ARG\n-l ARG,--length ARG\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }
    let mut fd = None;
    let (mut advice, mut offset, mut length) = (4, 0, 0);
    for o in p.options {
        let value = o
            .value
            .and_then(|v| v.to_str())
            .unwrap_or_else(|| fail("invalid argument"));
        let number = || byte_count(value).unwrap_or_else(|| fail("invalid number"));
        match o.name {
            "fd" => {
                fd = Some(
                    value
                        .parse::<i32>()
                        .ok()
                        .filter(|&n| n >= 0)
                        .unwrap_or_else(|| fail("invalid file descriptor")),
                )
            }
            "advice" => {
                advice = [
                    "normal",
                    "random",
                    "sequential",
                    "willneeded",
                    "dontneed",
                    "noreuse",
                ]
                .iter()
                .position(|&s| s == value)
                .unwrap_or_else(|| fail("invalid advice")) as i32
            }
            "offset" => offset = number(),
            "length" => length = number(),
            _ => unreachable!(),
        }
    }
    let file;
    let descriptor = match (fd, p.operands.as_slice()) {
        (Some(n), []) => n,
        (None, [path]) => {
            file = std::fs::File::open(path).unwrap_or_else(|e| {
                let mut msg = OsString::from("cannot open ");
                msg.push(path);
                msg.push(format!(": {}", bu_run::file_error(&e)));
                fail(msg)
            });
            file.as_raw_fd()
        }
        _ => fail("specify one file or descriptor"),
    };
    bu_sys::util::advise(descriptor, offset, length, advice)
        .unwrap_or_else(|e| fail(format!("failed to advise: {}", bu_run::file_error(&e))));
    ExitCode::SUCCESS
}
