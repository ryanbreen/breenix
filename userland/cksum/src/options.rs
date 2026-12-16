use super::{Algorithm, Diagnostics, ExitCode, Options};
use bu_opt::{Arg, Spec};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

const ALGORITHMS: &[&str] = &[
    "bsd", "sysv", "crc", "crc32b", "md5", "sha1", "sha224", "sha256", "sha384", "sha512", "sha2",
    "sha3", "blake2b", "sm3",
];

fn help(name: &str) -> String {
    let mut text=format!("Usage: {name} [OPTION]... [FILE]...\nCompute checksums of files. A dash or no files reads standard input.\n");
    if name == "cksum" {
        text.push_str("  -a, --algorithm=NAME  Choose crc (default), crc32b, bsd, sysv, md5, sha1,\n                        sha224, sha256, sha384, sha512, sha2, sha3 or blake2b\n      --base64          Encode digest bytes in base64\n      --raw             Write one digest as bytes without a filename\n      --untagged        Put the digest before the filename\n      --debug           Describe the computation on standard error\n");
    }
    text.push_str("  -b, --binary          Mark files with an asterisk\n  -t, --text            Mark files with a space (default)\n");
    if matches!(name, "cksum" | "b2sum") {
        text.push_str("  -l, --length=BITS     BLAKE2b uses whole bytes up to 512 bits\n");
        if name == "cksum" {
            text.push_str(
                "                        For sha2 and sha3 choose 224, 256, 384 or 512\n",
            );
        }
    }
    text.push_str("      --tag             Show the algorithm and enclose the name in parentheses\n  -z, --zero            Use literal names and a NUL record terminator\n  -c, --check           Verify the listed files against saved digests\nVerification options:\n      --ignore-missing  Skip absent files\n      --quiet           Omit successful results\n      --status          Return the outcome without a report\n      --strict          Fail if any record is malformed\n  -w, --warn            Identify malformed records by line number\n      --help            Display usage\n      --version         Display the release\n");
    text
}

fn table(name: &str) -> Vec<Spec> {
    let mut specs = vec![
        Spec::new("check", Some('c'), Arg::Flag),
        Spec::new("tag", None, Arg::Flag),
        Spec::new("zero", Some('z'), Arg::Flag),
        Spec::new("ignore-missing", None, Arg::Flag),
        Spec::new("quiet", None, Arg::Flag),
        Spec::new("status", None, Arg::Flag),
        Spec::new("strict", None, Arg::Flag),
        Spec::new("warn", Some('w'), Arg::Flag),
        Spec::new("help", None, Arg::Flag),
        Spec::new("version", None, Arg::Flag),
    ];
    if name == "cksum" {
        specs.extend([
            Spec::new("algorithm", Some('a'), Arg::Required),
            Spec::new("base64", None, Arg::Flag),
            Spec::new("raw", None, Arg::Flag),
            Spec::new("untagged", None, Arg::Flag),
            Spec::new("debug", None, Arg::Flag),
        ]);
    }
    specs.extend([
        Spec::new("binary", Some('b'), Arg::Flag),
        Spec::new("text", Some('t'), Arg::Flag),
    ]);
    if matches!(name, "cksum" | "b2sum") {
        specs.push(Spec::new("length", Some('l'), Arg::Required));
    }
    specs
}

pub(super) fn parse<'a>(
    diag: &Diagnostics,
    args: &'a [OsString],
) -> Result<(Options, Vec<&'a OsStr>), ExitCode> {
    let name = diag.0;
    let parsed = bu_opt::parse_bytes(
        &table(name),
        args,
        std::env::var_os("POSIXLY_CORRECT").is_some(),
        |_| false,
    )
    .map_err(|e| diag.usage_bytes(&e, 1))?;
    let mut opts = Options::default();
    let mut algorithm = match name {
        "cksum" => None,
        "b2sum" => Some("blake2b"),
        "md5sum" | "sha1sum" | "sha224sum" | "sha256sum" | "sha384sum" | "sha512sum" => {
            name.strip_suffix("sum")
        }
        _ => return Err(diag.usage("unknown checksum command", 127)),
    };
    let mut bits = None;
    let mut length = String::new();
    let mut tag = None;
    let mut mode = None;
    let mut verify_only = None;
    for opt in parsed.options {
        let raw = opt.value.unwrap_or_default();
        let quoted = || {
            String::from_utf8(bu_quote::Style::Locale.quote_bytes(raw.as_bytes()))
                .expect("locale quoting escapes invalid bytes")
        };
        match opt.name {
            "help" => return Err(diag.help(&help(name), 0)),
            "version" => return Err(diag.version(env!("CARGO_PKG_VERSION"), 0)),
            "algorithm" => {
                let Some(value) = raw.to_str().filter(|v| ALGORITHMS.contains(v)) else {
                    let mut msg = format!(
                        "invalid argument {} for ‘--algorithm’\nValid arguments are:",
                        quoted()
                    );
                    for item in ALGORITHMS {
                        msg.push_str(&format!("\n  - ‘{item}’"));
                    }
                    return Err(diag.usage(msg, 1));
                };
                algorithm = Some(value);
            }
            "length" => {
                length = quoted();
                let digits = raw.as_bytes().trim_ascii_start();
                bits = Some(
                    match std::str::from_utf8(digits).ok().map(str::parse::<usize>) {
                        Some(Ok(n)) => n,
                        Some(Err(e)) if *e.kind() == std::num::IntErrorKind::PosOverflow => {
                            usize::MAX
                        }
                        _ => return Err(diag.error(format!("invalid length: {length}"), 1)),
                    },
                );
            }
            "tag" | "untagged" => tag = Some(opt.name == "tag"),
            "binary" | "text" => mode = Some(opt.name == "binary"),
            "raw" => opts.raw = true,
            "base64" => opts.base64 = true,
            "debug" => opts.debug = true,
            "zero" => opts.zero = true,
            "check" => opts.check = true,
            option => {
                verify_only = Some(option);
                match option {
                    "status" => {
                        opts.status = true;
                        opts.quiet = false;
                        opts.warn = false;
                    }
                    "quiet" => {
                        opts.quiet = true;
                        opts.status = false;
                    }
                    "warn" => {
                        opts.warn = true;
                        opts.status = false;
                    }
                    "strict" => opts.strict = true,
                    "ignore-missing" => opts.ignore_missing = true,
                    _ => unreachable!(),
                }
            }
        }
    }
    opts.tag = tag.unwrap_or(name == "cksum");
    opts.binary = mode.unwrap_or(false);
    if opts.raw && opts.base64 {
        return Err(diag.usage("--base64 and --raw are mutually exclusive", 1));
    }
    if opts.raw && parsed.operands.len() > 1 {
        return Err(diag.error("the --raw option is not supported with multiple files", 1));
    }
    if opts.check {
        if opts.zero {
            return Err(diag.usage(
                "the --zero option is not supported when verifying checksums",
                1,
            ));
        }
        if tag == Some(true) {
            return Err(diag.usage(
                "the --tag option is meaningless when verifying checksums",
                1,
            ));
        }
        if mode.is_some() {
            return Err(diag.usage(
                "the --binary and --text options are meaningless when verifying checksums",
                1,
            ));
        }
    } else if let Some(option) = verify_only {
        return Err(diag.usage(
            format!("the --{option} option is meaningful only when verifying checksums"),
            1,
        ));
    }
    if opts.tag && mode == Some(false) {
        return Err(diag.usage(
            if name == "cksum" {
                "--text mode is only supported with --untagged"
            } else {
                "--tag does not support --text mode"
            },
            1,
        ));
    }
    if bits.is_some_and(|n| n != 0) && !matches!(algorithm, Some("blake2b" | "sha2" | "sha3")) {
        return Err(diag.error(
            "--length is only supported with --algorithm blake2b, sha2, or sha3",
            1,
        ));
    }
    opts.algorithm = match algorithm {
        None => None,
        Some("bsd") => Some(Algorithm::Bsd),
        Some("sysv") => Some(Algorithm::Sysv),
        Some("crc") => Some(Algorithm::Crc),
        Some("crc32b") => Some(Algorithm::Crc32b),
        Some("md5") => Some(Algorithm::Md5),
        Some("sha1") => Some(Algorithm::Sha1),
        Some("sm3") => return Err(diag.error("unsupported algorithm: ‘sm3’", 1)),
        Some(a @ ("sha2" | "sha3")) => {
            let n = match bits {
                _ if opts.check => 0,
                None => {
                    return Err(diag.error(
                        format!(
                            "--algorithm={a} requires specifying --length 224, 256, 384, or 512"
                        ),
                        1,
                    ))
                }
                Some(n @ (224 | 256 | 384 | 512)) => n,
                Some(_) => {
                    diag.error(format!("invalid length: {length}"), 1);
                    return Err(diag.error(
                        format!(
                            "digest length for ‘{}’ must be 224, 256, 384, or 512",
                            a.to_uppercase()
                        ),
                        1,
                    ));
                }
            };
            Some(if a == "sha2" {
                Algorithm::Sha2(n)
            } else {
                Algorithm::Sha3(n)
            })
        }
        Some("blake2b") => {
            let n = bits.unwrap_or(0);
            if n > 512 || !n.is_multiple_of(8) {
                diag.error(format!("invalid length: {length}"), 1);
                return Err(diag.error(
                    if n > 512 {
                        "maximum digest length for ‘BLAKE2b’ is 512 bits"
                    } else {
                        "length is not a multiple of 8"
                    },
                    1,
                ));
            }
            // A check file can mix different BLAKE2b digest sizes.
            Some(Algorithm::Blake(if opts.check {
                0
            } else if n == 0 {
                512
            } else {
                n
            }))
        }
        Some("sha224") => Some(Algorithm::Sha2(224)),
        Some("sha256") => Some(Algorithm::Sha2(256)),
        Some("sha384") => Some(Algorithm::Sha2(384)),
        Some("sha512") => Some(Algorithm::Sha2(512)),
        Some(_) => unreachable!(),
    };
    if opts.check && opts.algorithm.is_some_and(Algorithm::numeric) {
        return Err(diag.error(
            "--check is not supported with --algorithm={bsd,sysv,crc,crc32b}",
            1,
        ));
    }
    Ok((opts, parsed.operands))
}
