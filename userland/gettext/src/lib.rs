#![forbid(unsafe_code)]
mod catalog;
mod messages;
mod plural;
use bu_opt::{Arg, Spec};
pub use messages::Messages;
use std::{borrow::Cow, ffi::OsString, io::Write, os::unix::ffi::OsStrExt, process::ExitCode};

const HELP: &str = "Usage: gettext [OPTION]... [TEXTDOMAIN] MSGID
       gettext [OPTION]... -s [MSGID]...
Print the translation of a message, or the message if there is none.
  -d, --domain=TEXTDOMAIN   Look in the catalogs of TEXTDOMAIN.
  -c, --context=CONTEXT     Look for the message with this context.
  -e                        Expand backslash escapes, as echo -e does.
  -E                        Accepted for compatibility.
  -n                        With -s, leave out the final newline.
  -s                        Print every MSGID, then a newline.
  -h, --help                Show this summary.
  -V, --version             Print the release.
The variable TEXTDOMAIN also names the domain. TEXTDOMAINDIR names the directory
of the catalogs, which is /usr/share/locale without it.
";

const OPTIONS: &[Spec] = &[
    Spec::new("context", Some('c'), Arg::Required),
    Spec::new("domain", Some('d'), Arg::Required),
    Spec::short_only("expand", 'e'),
    Spec::short_only("ignored", 'E'),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::short_only("no-newline", 'n'),
    Spec::new("shell-script", Some('s'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("gettext");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::parse_native(OPTIONS, &args, true, |_| false) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let has = |name| parsed.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    let value = |name| parsed.options.iter().rfind(|o| o.name == name)?.value;
    let script = has("shell-script");
    let mut domain = value("domain");
    let ids = match &parsed.operands[..] {
        all if script => all,
        [] => return diag.error("missing arguments", 1),
        [id] => std::slice::from_ref(id),
        [operand, id] => {
            domain = Some(*operand);
            std::slice::from_ref(id)
        }
        _ => return diag.error("too many arguments", 1),
    };
    let mut catalogs = Messages::new(domain);
    let mut newline = script && !has("no-newline");
    let result = bu_diag::stdout(|out| {
        for (i, id) in ids.iter().enumerate() {
            if i != 0 {
                out.write_all(b" ")?;
            }
            let mut text = Cow::Borrowed(id.as_bytes());
            if has("expand") {
                let (expanded, stop) = expand(&text, true);
                text = expanded.into();
                newline &= !stop;
            }
            // Escapes in a translation stay as they are.
            if let Some(translation) = catalogs.translate(value("context"), &text, None) {
                text = translation.into();
            }
            out.write_all(&text)?;
        }
        if newline {
            out.write_all(b"\n")?;
        }
        Ok(())
    });
    diag.finish(result, 0)
}

/// Expand the escapes of echo(1): one letter, or up to three octal digits. With
/// `cut`, a `\c` goes away, and the second result reports it, also after a NUL
/// byte, which ends the message. Any other escape stays as it is.
pub fn expand(text: &[u8], cut: bool) -> (Vec<u8>, bool) {
    let mut out = Vec::with_capacity(text.len());
    let mut stop = false;
    let mut end = None;
    let mut rest = text;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let octal = tail.iter().take(3).take_while(|b| matches!(b, b'0'..=b'7'));
        let (value, len) = octal.fold((0u32, 0), |(n, len), &b| {
            (n * 8 + u32::from(b - b'0'), len + 1)
        });
        if len != 0 {
            // Three digits reach 777, and the low byte is kept.
            if value as u8 == 0 {
                end.get_or_insert(out.len());
            }
            out.push(value as u8);
            rest = &tail[len..];
            continue;
        }
        let expanded = match tail.first() {
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b'f') => 12,
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'v') => 11,
            Some(b'\\') => b'\\',
            Some(b'c') if cut => {
                stop = true;
                rest = &tail[1..];
                continue;
            }
            _ => {
                out.push(byte);
                continue;
            }
        };
        out.push(expanded);
        rest = &tail[1..];
    }
    out.truncate(end.unwrap_or(out.len()));
    (out, stop)
}
