//! blkdiscard(8): discard, securely discard, or zero a byte range of a block
//! device (Breenix need K38).
//!
//! The manual's safety rules hold: nothing happens without the device the
//! user names, and the device is opened exclusively (O_EXCL) unless --force,
//! so a mounted filesystem's device is refused. Breenix refuses that open
//! with EBUSY while the disk or partition is mounted, as Linux does. Breenix
//! discards only on devices that can and has no secure discard or zero-out
//! request yet; -s and -z report its refusal (exit status 2, as for any
//! device without the operation).
//!
//! The messages follow util-linux 2.41.5's blkdiscard as observed in the
//! pinned capture image on loop devices.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_part::units;
use bu_sys::{
    disk::Block,
    storage::{self, Clear},
};
use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{self, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::FileTypeExt, fs::OpenOptionsExt},
    },
    process::ExitCode,
    time::{Duration, Instant},
};

const OPTIONS: &[Spec] = &[
    Spec::new("force", Some('f'), Arg::Flag),
    Spec::new("offset", Some('o'), Arg::Required),
    Spec::new("length", Some('l'), Arg::Required),
    Spec::new("step", Some('p'), Arg::Required),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("secure", Some('s'), Arg::Flag),
    Spec::new("zeroout", Some('z'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const HELP: &str = "Usage: blkdiscard [OPTION]... DEVICE
Discard a range of DEVICE's sectors (all of them by default). Their data
is lost. The device is opened exclusively, so a mounted one is refused.
  -o, --offset BYTES  start here (a multiple of the sector size)
  -l, --length BYTES  clear this many bytes, stopping at the device's end
  -p, --step BYTES    clear this much per request
  -s, --secure        discard securely, erasing any copies too
  -z, --zeroout       write zeros rather than discarding
  -f, --force         open without exclusive access
  -q, --quiet         print no warnings
  -v, --verbose       print the range cleared
  -h, --help          show this help and exit
  -V, --version       show the version and exit
BYTES take KiB, MiB, and larger suffixes (the iB may be left out) or KB,
MB, and larger.
";

const EOPNOTSUPP: i32 = 95;

/// The range to clear, checked against the device as the manual says:
/// both ends aligned to the sector size, the start inside the device, and
/// the length cut at its end.
pub fn plan(offset: u64, length: Option<u64>, size: u64, sector: u64) -> Result<(u64, u64), String> {
    let sector = sector.max(1);
    if offset % sector != 0 {
        return Err(format!("offset {offset} is not aligned to sector size {sector}"));
    }
    if offset > size {
        return Err("offset is greater than device size".into());
    }
    let length = length.unwrap_or(size - offset).min(size - offset);
    if length % sector != 0 {
        return Err(format!("length {length} is not aligned to sector size {sector}"));
    }
    Ok((offset, length))
}

fn request_name(how: Clear) -> &'static str {
    match how {
        Clear::Discard => "BLKDISCARD",
        Clear::Secure => "BLKSECDISCARD",
        Clear::Zero => "BLKZEROOUT",
    }
}

fn done_line(device: &[u8], how: Clear, bytes: u64, offset: u64) -> Vec<u8> {
    let mut line = device.to_vec();
    let verb = if how == Clear::Zero { "Zero-filled" } else { "Discarded" };
    line.extend_from_slice(format!(": {verb} {bytes} bytes from the offset {offset}\n").as_bytes());
    line
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("blkdiscard");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let (mut force, mut quiet, mut verbose) = (false, false, false);
    let (mut offset, mut length, mut step) = (0, None, None);
    let mut how = Clear::Discard;
    for o in &parsed.options {
        let text = o.value.map(OsStr::as_bytes).unwrap_or_default();
        let number = |what: &str| {
            std::str::from_utf8(text).ok().and_then(units::parse).ok_or_else(|| {
                diag.error(
                    format_args!(
                        "failed to parse {what}: '{}': Invalid argument",
                        String::from_utf8_lossy(text)
                    ),
                    1,
                )
            })
        };
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "force" => force = true,
            "quiet" => quiet = true,
            "verbose" => verbose = true,
            "secure" => how = Clear::Secure,
            "zeroout" => how = Clear::Zero,
            "offset" => match number("offset") {
                Ok(n) => offset = n,
                Err(code) => return code,
            },
            "length" => match number("length") {
                Ok(n) => length = Some(n),
                Err(code) => return code,
            },
            _ => match number("step") {
                Ok(n) => step = Some(n),
                Err(code) => return code,
            },
        }
    }
    let path = match parsed.operands[..] {
        [] => return diag.error("no device specified", 1),
        [one] => one,
        _ => return diag.usage("unexpected number of arguments", 1),
    };
    let name = path.as_bytes();
    let mut open = OpenOptions::new();
    open.read(true).write(true);
    if !force {
        open.custom_flags(bu_sys::OpenFlags::EXCL as i32);
    }
    let mut device = match open.open(path) {
        Ok(f) => f,
        Err(e) => {
            return diag.error(
                format_args!("cannot open {}: {}", path.to_string_lossy(), bu_diag::file_error(&e)),
                1,
            )
        }
    };
    match device.metadata() {
        Ok(m) if m.file_type().is_block_device() => {}
        Ok(_) => return diag.plain_operand(path, "not a block device"),
        Err(e) => return diag.plain_operand(path, bu_diag::file_error(&e)),
    }
    let size = match Block::Size.apply(device.as_fd()) {
        Ok(n) => n,
        Err(e) => return diag.plain_operand(path, format_args!("BLKGETSIZE64 ioctl failed: {}", bu_diag::file_error(&e))),
    };
    let sector = match Block::Sector.apply(device.as_fd()) {
        Ok(n) => n,
        Err(e) => return diag.plain_operand(path, format_args!("BLKSSZGET ioctl failed: {}", bu_diag::file_error(&e))),
    };
    let (offset, length) = match plan(offset, length, size, sector) {
        Ok(range) => range,
        Err(why) => return diag.plain_operand(path, why),
    };
    if force {
        if !quiet {
            let _ = writeln!(io::stderr(), "blkdiscard: Operation forced, data will be lost!");
        }
    } else if !quiet {
        if let Some(sig) = bu_probe::probe(&mut device).ok().and_then(|s| s.into_iter().next()) {
            let what = if sig.partition { "partition" } else { "file system" };
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"blkdiscard: ");
            let _ = err.write_all(name);
            let _ = writeln!(err, " contains existing {what} ({}).", sig.kind);
        }
    }
    let step = match step {
        Some(s) if s > 0 => s,
        _ => length.max(1),
    };
    let (mut at, end) = (offset, offset + length);
    let mut last_report = Instant::now();
    let mut out = bu_sys::Stdout;
    while at < end {
        let chunk = step.min(end - at);
        if let Err(e) = storage::clear(&device, how, at, chunk) {
            let mut err = io::stderr().lock();
            let _ = write!(err, "blkdiscard: {}: ", request_name(how));
            let _ = err.write_all(name);
            let _ = writeln!(err, " ioctl failed: {}", bu_diag::file_error(&e));
            return ExitCode::from(if e.raw_os_error() == Some(EOPNOTSUPP) { 2 } else { 1 });
        }
        at += chunk;
        // With --step, -v reports the progress about once a second.
        if verbose && at < end && last_report.elapsed() >= Duration::from_secs(1) {
            let _ = out.write_all(&done_line(name, how, at - offset, offset));
            last_report = Instant::now();
        }
    }
    if verbose && length > 0 {
        let _ = out.write_all(&done_line(name, how, length, offset));
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    // The reference's answers on an 8 MiB loop device with 512-byte sectors.
    #[test]
    fn ranges_follow_the_manual() {
        const SIZE: u64 = 8 << 20;
        assert_eq!(plan(0, None, SIZE, 512), Ok((0, SIZE)));
        assert_eq!(plan(4 << 20, Some(16 << 20), SIZE, 512), Ok((4 << 20, 4 << 20)));
        assert_eq!(
            plan(100, None, SIZE, 512),
            Err("offset 100 is not aligned to sector size 512".into())
        );
        assert_eq!(
            plan(0, Some(100), SIZE, 512),
            Err("length 100 is not aligned to sector size 512".into())
        );
        assert_eq!(plan(16 << 20, None, SIZE, 512), Err("offset is greater than device size".into()));
        assert_eq!(plan(0, Some(0), SIZE, 512), Ok((0, 0)));
    }

    #[test]
    fn report_lines() {
        assert_eq!(
            done_line(b"/dev/loop0", Clear::Discard, 1048576, 1048576),
            b"/dev/loop0: Discarded 1048576 bytes from the offset 1048576\n"
        );
        assert_eq!(
            done_line(b"/dev/loop0", Clear::Zero, 4096, 0),
            b"/dev/loop0: Zero-filled 4096 bytes from the offset 0\n"
        );
    }
}
