#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_uuid::Uuid;
use std::time::SystemTime;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: uuidgen [OPTIONS]
Print one identifier per line. Random generation is the default.
  -r, --random       Use version 4
  -t, --time         Use version 1 with a random multicast node
  -6, --time-v6      Put the Gregorian timestamp first
  -7, --time-v7      Put Unix milliseconds first
  -m, --md5          Hash a namespace and name for version 3
  -s, --sha1         Hash a namespace and name for version 5
  -n, --namespace NS Use a UUID, @dns, @url, @oid, or @x500
  -N, --name NAME    Supply the bytes to hash
  -x, --hex          Decode NAME as pairs of hex digits
  -C, --count N      Produce N identifiers
  -h, --help         Show this usage
  -V, --version      Show the release
";

fn generate(version: u8) -> io::Result<Uuid> {
    let mut bytes = [0; 16];
    if bu_sys::random_bytes(&mut bytes)? != bytes.len() {
        return Err(io::Error::other("incomplete random input"));
    }
    if version == 4 {
        return Ok(Uuid::v4(bytes));
    }
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(match version {
        1 => Uuid::v1(now, bytes),
        6 => Uuid::v6(now, bytes),
        _ => Uuid::v7(now, bytes),
    })
}

fn decode(name: &[u8]) -> Option<Vec<u8>> {
    name.chunks(2)
        .map(|pair| {
            let [a, b] = *pair else { return None };
            Some((char::from(a).to_digit(16)? * 16 + char::from(b).to_digit(16)?) as u8)
        })
        .collect()
}

const OPTIONS: &[Spec] = &[
    Spec::new("random", Some('r'), Arg::Flag),
    Spec::new("time", Some('t'), Arg::Flag),
    Spec::new("time-v6", Some('6'), Arg::Flag),
    Spec::new("time-v7", Some('7'), Arg::Flag),
    Spec::new("md5", Some('m'), Arg::Flag),
    Spec::new("sha1", Some('s'), Arg::Flag),
    Spec::new("namespace", Some('n'), Arg::Required),
    Spec::new("name", Some('N'), Arg::Required),
    Spec::new("hex", Some('x'), Arg::Flag),
    Spec::new("count", Some('C'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("uuidgen");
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

    let mut version = None;
    let mut count = 1u64;
    let (mut namespace, mut name, mut hex) = (None, None, false);
    for o in parsed.options {
        let method = match o.name {
            "namespace" => {
                namespace = o.value;
                continue;
            }
            "name" => {
                name = o.value;
                continue;
            }
            "hex" => {
                hex = true;
                continue;
            }
            "count" => {
                let Some(n) = o.value.and_then(OsStr::to_str).and_then(|s| s.parse().ok()) else {
                    return diag.error("invalid count", 1);
                };
                count = n;
                continue;
            }
            "random" => 4,
            "time" => 1,
            "time-v6" => 6,
            "time-v7" => 7,
            "md5" => 3,
            "sha1" => 5,
            _ => unreachable!(),
        };
        if version.replace(method).is_some_and(|v| v != method) {
            return diag.error("generation methods are mutually exclusive", 1);
        }
    }
    if !parsed.operands.is_empty() {
        return diag.usage("unexpected argument", 1);
    }
    let version = version.unwrap_or(4);
    let fixed = if matches!(version, 3 | 5) {
        let Some(ns) = namespace else {
            return diag.usage("--md5 or --sha1 requires --namespace argument", 1);
        };
        let Some(ns) = Uuid::namespace(ns.as_bytes()) else {
            return diag.error("invalid namespace UUID", 1);
        };
        let Some(name) = name else {
            return diag.usage("--md5 or --sha1 requires --name argument", 1);
        };
        let decoded;
        let bytes = if hex {
            let Some(v) = decode(name.as_bytes()) else {
                return diag.error("invalid hexadecimal name", 1);
            };
            decoded = v;
            &decoded[..]
        } else {
            name.as_bytes()
        };
        Some(if version == 3 {
            ns.v3(bytes)
        } else {
            ns.v5(bytes)
        })
    } else {
        if namespace.is_some() || name.is_some() || hex {
            return diag.usage("name options require --md5 or --sha1", 1);
        }
        None
    };
    diag.finish(
        bu_io::stdout(|out| {
            for _ in 0..count {
                let id = match fixed {
                    Some(id) => id,
                    None => generate(version)?,
                };
                writeln!(out, "{id}")?;
            }
            Ok(())
        }),
        0,
    )
}
