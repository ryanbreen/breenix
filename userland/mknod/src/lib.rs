#![forbid(unsafe_code)]
mod mode;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = "Usage: mknod [OPTION]... NAME TYPE [MAJOR MINOR]
Create a pipe (p), block device (b) or character device (c or u).
Use decimal, leading-zero octal or 0x hexadecimal device numbers.
  -m, --mode=MODE  Set octal or symbolic permissions
  -Z, --context[=LABEL]  Request security labeling (unavailable)
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("mode", Some('m'), Arg::Required),
    Spec::new("context", None, Arg::Optional),
    Spec::new("", Some('Z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("mknod", env!("CARGO_PKG_VERSION"), argv)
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
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.help(if name == "mkfifo" {"Usage: mkfifo [OPTION]... NAME...\nCreate named pipes.\n  -m, --mode=MODE  Set octal or symbolic permissions\n  -Z, --context[=LABEL]  Request security labeling (unavailable)\n      --help       Show usage\n      --version    Show the release\n"} else {HELP}, 0),
            "version" => return diag.version(version, 0),
            _ => {}
        }
    }
    let operands = parsed.operands;

    let mut requested = None;
    for option in parsed.options {
        match option.name {
            "mode" => requested = option.value,
            "context" if option.value.is_some() => {
                diag.error(
                    "warning: ignoring --context; it requires an SELinux/SMACK-enabled kernel",
                    0,
                );
            }
            _ => {}
        }
    }
    // This process creates only the requested nodes and exits. Leaving the
    // mask alone for the default lets the kernel apply it atomically.
    let permissions = if let Some(value) = requested {
        match value
            .to_str()
            .ok_or("invalid mode")
            .and_then(|text| mode::permissions(text, bu_sys::replace_umask(0)))
        {
            Ok(bits) => bits,
            Err(e) => return diag.error(e, 1),
        }
    } else {
        0o666
    };
    if operands.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let fifo = name == "mkfifo";
    let (kind, device) = if fifo {
        (bu_sys::S_IFIFO, 0)
    } else {
        match node(&operands, &diag) {
            Ok(value) => value,
            Err(status) => return status,
        }
    };
    let paths = if fifo { &operands[..] } else { &operands[..1] };
    let mut status = ExitCode::SUCCESS;
    for path in paths {
        if let Err(e) = bu_sys::make_node(Path::new(path), kind | permissions, device) {
            let prefix = if fifo { "cannot create fifo " } else { "" };
            let reason = bu_diag::file_error(&e);
            let quoted = if fifo {
                bu_quote::diagnostic(path)
            } else {
                String::from_utf8(Style::ShellEscape.quote_bytes(path.as_encoded_bytes()))
                    .expect("shell escape quotes malformed bytes")
            };
            status = diag.error(format!("{prefix}{quoted}: {reason}"), 1);
        }
    }
    status
}

fn number(arg: &OsStr) -> Option<u64> {
    let text = arg.to_str()?.trim_ascii_start();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if text.starts_with('0') {
        u64::from_str_radix(text, 8).ok()
    } else {
        text.parse().ok()
    }
}

fn node(args: &[&OsStr], diag: &Diagnostics<'_>) -> Result<(u32, u64), ExitCode> {
    let quote = |i: usize| bu_quote::locale(args[i]);
    let ty = args
        .get(1)
        .and_then(|s| s.as_encoded_bytes().first())
        .copied();
    let count = if ty == Some(b'p') { 2 } else { 4 };
    if args.len() < count {
        let hint = if args.len() == 2 {
            "\nSpecial files require major and minor device numbers."
        } else {
            ""
        };
        return Err(diag.usage(
            format!("missing operand after {}{hint}", quote(args.len() - 1)),
            1,
        ));
    }
    if args.len() > count {
        let hint = if count == 2 && args.len() == 4 {
            "\nFifos do not have major and minor device numbers."
        } else {
            ""
        };
        return Err(diag.usage(format!("extra operand {}{hint}", quote(count)), 1));
    }
    let kind = match ty {
        Some(b'p') => return Ok((bu_sys::S_IFIFO, 0)),
        Some(b'b') => bu_sys::S_IFBLK,
        Some(b'c' | b'u') => bu_sys::S_IFCHR,
        _ => return Err(diag.usage(format!("invalid device type {}", quote(1)), 1)),
    };
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    use bu_sys::device::{encode, MAX_MAJOR, MAX_MINOR};
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    const MAX_MAJOR: u64 = 0xfff;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    const MAX_MINOR: u64 = 0xfffff;
    let major = number(args[2])
        .filter(|&n| n <= MAX_MAJOR)
        .ok_or_else(|| diag.error(format!("invalid major device number {}", quote(2)), 1))?;
    let minor = number(args[3])
        .filter(|&n| n & !MAX_MINOR == 0)
        .ok_or_else(|| diag.error(format!("invalid minor device number {}", quote(3)), 1))?;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let device = encode(major, minor);
    // Breenix dev_t carries a 12-bit major between the low and high minor bits.
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    let device = (major << 8) | (minor & 255) | ((minor & !255) << 12);
    Ok((kind, device))
}
