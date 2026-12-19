//! sum(1) — compute legacy checksums.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: sum [OPTION]... [FILE]...
Print the checksum and rounded block count. A dash or no files reads standard input.
  -r  Rotate the BSD checksum and use 1024-byte blocks (default).
  -s, --sysv  Fold the byte sum and count 512-byte blocks.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::short_only("r", 'r'),
    Spec::new("sysv", Some('s'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("sum");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    let sysv = parsed.options.last().is_some_and(|o| o.name == "sysv");
    let mut files = parsed.operands;
    let implicit = files.is_empty();
    if implicit {
        files.push(OsStr::new("-"));
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let result = bu_io::input(file).and_then(|mut input| {
                let mut sum = 0u32;
                let mut len = 0u64;
                loop {
                    let buf = input.fill_buf()?;
                    if buf.is_empty() {
                        break;
                    }
                    if sysv {
                        for &v in buf {
                            sum = sum.wrapping_add(v as u32);
                        }
                    } else {
                        for &v in buf {
                            sum = (sum as u16).rotate_right(1).wrapping_add(v as u16) as u32;
                        }
                    }
                    let n = buf.len();
                    len += n as u64;
                    input.consume(n);
                }
                Ok((sum, len))
            });
            let (mut sum, len) = match result {
                Ok(pair) => pair,
                Err(e) => {
                    failed = true;
                    diag.operand(file, bu_diag::file_error(&e));
                    continue;
                }
            };
            if sysv {
                sum = (sum & 65535) + (sum >> 16);
                write!(out, "{} {}", (sum & 65535) + (sum >> 16), len.div_ceil(512))?;
            } else {
                write!(out, "{sum:05} {:5}", len.div_ceil(1024))?;
            }
            if !implicit {
                out.write_all(b" ")?;
                out.write_all(file.as_bytes())?;
            }
            writeln!(out)?;
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt};
