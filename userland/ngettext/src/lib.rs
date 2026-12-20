#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt, process::ExitCode};

const HELP: &str = "Usage: ngettext [OPTION]... [TEXTDOMAIN] MSGID MSGID-PLURAL COUNT
Print MSGID when COUNT is 1, and MSGID-PLURAL otherwise. Breenix reads no
message catalogs, so the text stays untranslated.
  -d, --domain=TEXTDOMAIN   Accepted. No catalog is looked up.
  -c, --context=CONTEXT     Accepted. No catalog is looked up.
  -e                        Expand backslash escapes, as echo -e does.
  -E                        Accepted for compatibility.
  -h, --help                Show this summary.
  -V, --version             Print the release.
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
    let (one, many, count) = match parsed.operands[..] {
        [one, many, count] | [_, one, many, count] => (one, many, count),
        [] | [_] | [_, _] => return diag.error("missing arguments", 1),
        _ => return diag.error("too many arguments", 1),
    };
    // A count that is not a number, or does not fit, takes the plural.
    let count = std::str::from_utf8(count.as_bytes().trim_ascii_start());
    let single = count.is_ok_and(|count| count.parse() == Ok(1u64));
    let message = if single { one } else { many }.as_bytes();
    let result = bu_diag::stdout(|out| {
        if has("expand") {
            out.write_all(&gettext::expand(message, false).0)
        } else {
            out.write_all(message)
        }
    });
    diag.finish(result, 0)
}
