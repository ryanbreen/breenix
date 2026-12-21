//! stdbuf(1). Pass canonical byte counts to both standard stream runtimes.
#![forbid(unsafe_code)]
use bu_run::*;
use std::ffi::OsStr;
fn mode(value: &OsStr) -> Option<String> {
    let s = value.to_str()?;
    if s == "L" {
        return Some(s.into());
    }
    let i = s.bytes().take_while(u8::is_ascii_digit).count();
    let mut n = s[..i].parse::<usize>().ok()?;
    if i < s.len() {
        let power = b"KMGTPEZYRQ"
            .iter()
            .position(|&c| c == s.as_bytes()[i].to_ascii_uppercase())?
            + 1;
        let base = match &s[i + 1..] {
            "" | "iB" => 1024,
            "B" => 1000,
            _ => return None,
        };
        for _ in 0..power {
            n = n.checked_mul(base)?;
        }
    }
    (n <= isize::MAX as usize).then(|| n.to_string())
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    const HELP:&str="[-i MODE] [-o MODE] [-e MODE] COMMAND [ARG]...\nSet input, output or error buffering. Use 0 for immediate I/O, L for output lines or a size in bytes (K, KB, KiB and larger units accepted).";
    let p = options(
        "stdbuf",
        env!("CARGO_PKG_VERSION"),
        &args,
        [
            Spec::new("input", Some('i'), Required),
            Spec::new("output", Some('o'), Required),
            Spec::new("error", Some('e'), Required),
        ],
        HELP,
    );
    if p.options.is_empty() {
        usage("stdbuf", "you must specify a buffering mode option")
    }
    let mut cmd = command("stdbuf", &p.operands);
    for opt in p.options {
        let value = opt.value.unwrap();
        // The reference quotes the mode for the locale, escaping bytes that
        // are not printable characters as octal (‘a\377b’).
        let m = mode(value).unwrap_or_else(|| {
            let quoted = bu_quote::Style::Locale.quote_bytes(value.as_encoded_bytes());
            let mut msg = std::ffi::OsString::from("invalid mode ");
            msg.push(<OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&quoted));
            fail("stdbuf", msg, 125)
        });
        let name = match opt.name {
            "input" if m == "L" => usage("stdbuf", "line buffering stdin is meaningless"),
            "input" => "_STDBUF_I",
            "output" => "_STDBUF_O",
            _ => "_STDBUF_E",
        };
        cmd.env(name, m);
    }
    exec("stdbuf", cmd)
}
