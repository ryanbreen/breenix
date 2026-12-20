#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use std::{borrow::Cow, ffi::OsString, io::Write, os::unix::ffi::OsStrExt, process::ExitCode};

const HELP: &str = "Usage: ngettext [OPTION]... [TEXTDOMAIN] MSGID MSGID-PLURAL COUNT
Print the translation of a message in the form for COUNT. Without a translation,
print MSGID when COUNT is 1, and MSGID-PLURAL otherwise.
  -d, --domain=TEXTDOMAIN   Look in the catalogs of TEXTDOMAIN.
  -c, --context=CONTEXT     Look for the message with this context.
  -e                        Expand backslash escapes, as echo -e does.
  -E                        Accepted for compatibility.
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
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("ngettext");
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
    let (domain, one, many, n) = match parsed.operands[..] {
        [one, many, n] => (value("domain"), one, many, n),
        [domain, one, many, n] => (Some(domain), one, many, n),
        [] | [_] | [_, _] => return diag.error("missing arguments", 1),
        _ => return diag.error("too many arguments", 1),
    };
    let n = count(n.as_bytes());
    let text = |id| {
        if has("expand") {
            Cow::Owned(gettext::expand(id, false).0)
        } else {
            Cow::Borrowed(id)
        }
    };
    let id = text(one.as_bytes());
    let translation = gettext::Messages::new(domain).translate(value("context"), &id, Some(n));
    let message = match translation {
        Some(translation) => translation.into(),
        None if n == 1 => id,
        None => text(many.as_bytes()),
    };
    diag.finish(bu_diag::stdout(|out| out.write_all(&message)), 0)
}

/// COUNT as strtoul(3) reads it, where a minus sign wraps. Text that is not a
/// number, or does not fit, counts as 99, as observed with the reference.
fn count(text: &[u8]) -> u64 {
    let space = |b: &&u8| matches!(b, b' ' | b'\t'..=b'\r');
    let text = &text[text.iter().take_while(space).count()..];
    let (negative, digits) = match text {
        [b'-', digits @ ..] => (true, digits),
        [b'+', digits @ ..] => (false, digits),
        digits => (false, digits),
    };
    let value = digits.iter().try_fold(0u64, |value, b| {
        let digit = b.is_ascii_digit().then(|| u64::from(b - b'0'))?;
        value.checked_mul(10)?.checked_add(digit)
    });
    match value.filter(|_| !digits.is_empty()) {
        Some(value) if negative => value.wrapping_neg(),
        Some(value) => value,
        None => 99,
    }
}
