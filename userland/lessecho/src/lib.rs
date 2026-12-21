//! lessecho(1) works on bytes, including numeric character options.
#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
fn invalid() -> ! {
    bu_run::fail("lessecho", "invalid option", 1)
}
fn numeric(v: &[u8]) -> u8 {
    let s = std::str::from_utf8(v).unwrap_or_else(|_| invalid());
    let (s, r) = if let Some(h) = s.strip_prefix("0x") {
        (h, 16)
    } else if s.starts_with('0') {
        (s, 8)
    } else {
        (s, 10)
    };
    u8::from_str_radix(s, r).unwrap_or_else(|_| invalid())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let (mut open, mut close, mut escape) = (b'"', b'"', Some(b'\\'));
    let mut meta = [false; 256];
    let mut always = false;
    let mut words = argv.skip(1).peekable();
    while words
        .peek()
        .is_some_and(|w| w.as_encoded_bytes().starts_with(b"-") && w != "-")
    {
        let a = words.next().unwrap();
        match a.as_encoded_bytes() {
            b"--" => break,
            b"--version" => {
                println!("lessecho {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            b"--help" => {
                println!("Usage: lessecho [-a] [-mBYTE] [-eBYTE] [-oOPEN] [-cCLOSE] WORD...\nUse -e- for quotes. Numeric forms are -n, -f, -p, and -d.");
                return ExitCode::SUCCESS;
            }
            b"-a" => always = true,
            [b'-', op, v @ ..] => {
                let byte = || *v.first().unwrap_or_else(|| invalid());
                match op {
                    b'e' => escape = (v != b"-").then(byte),
                    b'f' => escape = Some(numeric(v)),
                    b'o' => open = byte(),
                    b'c' => close = byte(),
                    b'p' => open = numeric(v),
                    b'd' => close = numeric(v),
                    b'm' => meta[byte() as usize] = true,
                    b'n' => meta[numeric(v) as usize] = true,
                    _ => invalid(),
                }
            }
            _ => invalid(),
        }
    }
    let mut out = Vec::new();
    for (i, w) in words.enumerate() {
        if i > 0 {
            out.push(b' ')
        }
        let bytes = w.as_encoded_bytes();
        let quote = always || (escape.is_none() && bytes.iter().any(|&b| meta[b as usize]));
        if quote {
            out.push(open)
        }
        for &b in bytes {
            if !quote && meta[b as usize] {
                out.extend(escape)
            }
            out.push(b)
        }
        if quote {
            out.push(close)
        }
    }
    out.push(b'\n');
    if io::stdout().lock().write_all(&out).is_err() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
