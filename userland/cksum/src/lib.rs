//! Shared driver for cksum and the single-algorithm commands.
#![forbid(unsafe_code)]
mod check;
mod options;

use bu_diag::Diagnostics;
use std::{
    ffi::OsStr,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Algorithm {
    Bsd,
    Sysv,
    Crc,
    Crc32b,
    Md5,
    Sha1,
    Sha2(usize),
    Sha3(usize),
    Blake(usize),
}

impl Algorithm {
    fn label(self) -> String {
        match self {
            Self::Bsd => "BSD".into(),
            Self::Sysv => "SYSV".into(),
            Self::Crc => "CRC".into(),
            Self::Crc32b => "CRC32B".into(),
            Self::Md5 => "MD5".into(),
            Self::Sha1 => "SHA1".into(),
            Self::Sha2(0) => "SHA2".into(),
            Self::Sha3(0) => "SHA3".into(),
            Self::Sha2(n) => format!("SHA{n}"),
            Self::Sha3(n) => format!("SHA3-{n}"),
            Self::Blake(0 | 512) => "BLAKE2b".into(),
            Self::Blake(n) => format!("BLAKE2b-{n}"),
        }
    }

    fn numeric(self) -> bool {
        matches!(self, Self::Bsd | Self::Sysv | Self::Crc | Self::Crc32b)
    }

    fn digest(self, path: &OsStr) -> io::Result<(Vec<u8>, u64)> {
        let mut input = bu_io::input(path)?;
        let (name, bits) = match self {
            Self::Bsd | Self::Sysv => return sum(input, self == Self::Bsd),
            Self::Crc => ("crc", None),
            Self::Crc32b => ("crc32b", None),
            Self::Md5 => ("md5", None),
            Self::Sha1 => ("sha1", None),
            Self::Sha2(n) => ("sha2", Some(n)),
            Self::Sha3(n) => ("sha3", Some(n)),
            Self::Blake(n) => ("blake2b", Some(n)),
        };
        let mut engine = bu_hash::new(name, bits).ok_or(io::ErrorKind::InvalidInput)?;
        let mut count = 0;
        loop {
            let block = input.fill_buf()?;
            if block.is_empty() {
                break;
            }
            engine.update(block);
            let len = block.len();
            count += len as u64;
            input.consume(len);
        }
        Ok((engine.finish(), count))
    }
}

// The two traditional sum formats use a rotating 16-bit accumulator
// or an additive 32-bit accumulator with end-around carry at EOF.
fn sum(mut input: impl BufRead, bsd: bool) -> io::Result<(Vec<u8>, u64)> {
    let mut count = 0;
    let mut acc = 0u32;
    loop {
        let block = input.fill_buf()?;
        if block.is_empty() {
            break;
        }
        for &b in block {
            if bsd {
                acc = (acc as u16).rotate_right(1).wrapping_add(b as u16) as u32;
            } else {
                acc = acc.wrapping_add(b as u32);
            }
        }
        let len = block.len();
        count += len as u64;
        input.consume(len);
    }
    while acc > 0xffff {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    Ok(((acc as u16).to_be_bytes().to_vec(), count))
}

#[derive(Default)]
struct Options {
    algorithm: Option<Algorithm>,
    tag: bool,
    binary: bool,
    zero: bool,
    raw: bool,
    base64: bool,
    check: bool,
    quiet: bool,
    status: bool,
    strict: bool,
    warn: bool,
    ignore_missing: bool,
    debug: bool,
}

impl Options {
    fn print(
        &self,
        out: &mut impl Write,
        path: &OsStr,
        implicit: bool,
        bytes: &[u8],
        count: u64,
    ) -> io::Result<()> {
        if self.raw {
            return out.write_all(bytes);
        }
        let alg = self.algorithm.unwrap_or(Algorithm::Crc);
        let name = path.as_bytes();
        if alg.numeric() {
            let number = bytes.iter().fold(0u32, |n, &b| (n << 8) | u32::from(b));
            match alg {
                Algorithm::Bsd => write!(out, "{number:05} {:5}", count.div_ceil(1024))?,
                Algorithm::Sysv => write!(out, "{number} {}", count.div_ceil(512))?,
                _ => write!(out, "{number} {count}")?,
            }
            if !implicit {
                out.write_all(b" ")?;
                out.write_all(name)?;
            }
        } else {
            let escape = !self.zero && name.iter().any(|b| matches!(b, b'\\' | b'\n' | b'\r'));
            if escape {
                out.write_all(b"\\")?;
            }
            if self.tag {
                write!(out, "{} (", alg.label())?;
                filename(out, name, escape)?;
                out.write_all(b") = ")?;
            }
            if self.base64 {
                basenc::write_base64(bytes, out)?;
            } else {
                for b in bytes {
                    write!(out, "{b:02x}")?;
                }
            }
            if !self.tag {
                out.write_all(if self.binary { b" *" } else { b"  " })?;
                filename(out, name, escape)?;
            }
        }
        out.write_all(if self.zero { b"\0" } else { b"\n" })
    }
}

fn filename(out: &mut impl Write, name: &[u8], escape: bool) -> io::Result<()> {
    if !escape {
        return out.write_all(name);
    }
    for b in name {
        out.write_all(match b {
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\\' => b"\\\\",
            _ => std::slice::from_ref(b),
        })?;
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("cksum", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let (opts, mut paths) = match options::parse(&diag, version, &args) {
        Ok(v) => v,
        Err(status) => return status,
    };
    let implicit = paths.is_empty();
    if implicit {
        paths.push(OsStr::new("-"));
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for path in paths {
            if opts.check {
                failed |= !opts.verify(&diag, out, path)?;
            } else {
                let alg = opts.algorithm.unwrap_or(Algorithm::Crc);
                if opts.debug {
                    diag.error(
                        format_args!("{}: portable Rust implementation", alg.label()),
                        0,
                    );
                }
                if let Some((bytes, count)) = diag.input_result(path, alg.digest(path), &mut failed)
                {
                    opts.print(out, path, implicit, &bytes, count)?;
                    out.flush()?;
                }
            }
        }
        Ok(())
    });
    diag.finish(result, u8::from(failed))
}
