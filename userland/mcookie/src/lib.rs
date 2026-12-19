//! mcookie(1) — generate a random X authority cookie.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: mcookie [OPTION]...
Print 128 random bits in lowercase hexadecimal. Additional input is mixed
with the system random source and never replaces it.
  -f, --file FILE  Mix in bytes from FILE or use a dash for standard input.
  -m, --max-size N  Limit each extra source to N bytes. K and KiB multiply by 1024, and KB by 1000.
  -v, --verbose  Report source sizes to standard error.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("max-size", Some('m'), Arg::Required),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("mcookie");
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

    let mut sources = Vec::new();
    let mut max = u64::MAX;
    let mut verbose = false;
    for o in parsed.options {
        match o.name {
            "file" => sources.push(o.value.unwrap()),
            "max-size" => {
                let Some(n) = o.value.unwrap().to_str().and_then(size) else {
                    return diag.error("invalid size", 1);
                };
                max = n;
            }
            "verbose" => verbose = true,
            _ => {}
        }
    }
    if !parsed.operands.is_empty() {
        return diag.usage("unexpected operand", 1);
    }
    let mut hash = bu_hash::new("md5", None).unwrap();
    let mut buf = [0; 8192];
    for file in sources {
        let mut input = match bu_io::input(file) {
            Ok(f) => f.take(max),
            Err(e) => return diag.operand(file, bu_diag::file_error(&e)),
        };
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hash.update(&buf[..n]),
                Err(e) => return diag.operand(file, bu_diag::file_error(&e)),
            }
        }
        if verbose {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "Got {} bytes from ", max - input.limit())
                .and_then(|_| err.write_all(file.as_bytes()))
                .and_then(|_| writeln!(err));
        }
    }
    let cookie = match finish_cookie(hash, bu_sys::random_bytes) {
        Ok(bytes) => bytes,
        Err(e) => return diag.error(e, 1),
    };
    if verbose {
        let _ = writeln!(std::io::stderr(), "Got 128 bytes from getrandom() function");
    }
    diag.finish(
        bu_io::stdout(|out| {
            for b in cookie {
                write!(out, "{b:02x}")?;
            }
            writeln!(out)
        }),
        0,
    )
}
use std::{
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
};
fn size(s: &str) -> Option<u64> {
    let (digits, suffix) = s.split_at(s.bytes().take_while(u8::is_ascii_digit).count());
    let n: u64 = digits.parse().ok()?;
    if suffix.is_empty() {
        return Some(n);
    }
    let exp = "KMGTPEZY".find(suffix.chars().next()?.to_ascii_uppercase())? as u32 + 1;
    let base: u64 = match &suffix[1..] {
        "" | "iB" => 1024,
        "B" => 1000,
        _ => return None,
    };
    n.checked_mul(base.checked_pow(exp)?)
}

fn finish_cookie(
    mut hash: Box<dyn bu_hash::Digest>,
    fill: impl FnOnce(&mut [u8]) -> std::io::Result<usize>,
) -> std::io::Result<Vec<u8>> {
    let mut random = [0; 128];
    if fill(&mut random)? != random.len() {
        return Err(std::io::Error::other("incomplete random input"));
    }
    hash.update(&random);
    Ok(hash.finish())
}

#[test]
fn cookie_depends_on_system_bytes() {
    let cookie = |byte| {
        finish_cookie(bu_hash::new("md5", None).unwrap(), |buf| {
            buf.fill(byte);
            Ok(buf.len())
        })
        .unwrap()
    };
    assert_ne!(cookie(0), cookie(1));
}
