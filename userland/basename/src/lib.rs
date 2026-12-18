#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const HELP: &str = "Usage: basename NAME [SUFFIX]
       basename [OPTION]... NAME...
Print the last path component, dropping a matching suffix if any.
  -a, --multiple       Treat each operand as a path
  -s, --suffix=TEXT    Strip TEXT from each name (implies -a)
  -z, --zero           Separate records with NUL
      --help           Show usage
      --version        Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("multiple", Some('a'), Arg::Flag),
    Spec::new("suffix", Some('s'), Arg::Required),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn component<'a>(path: &'a [u8], suffix: &[u8]) -> &'a [u8] {
    let trimmed = &path[..path.iter().rposition(|&b| b != b'/').map_or(0, |i| i + 1)];
    if trimmed.is_empty() && !path.is_empty() {
        return b"/";
    }
    let name = trimmed.rsplit(|&b| b == b'/').next().unwrap_or_default();
    name.strip_suffix(suffix)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("basename");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::parse(OPTIONS, &args, true) {
        Ok(value) => value,
        Err(e) => return diag.usage(e, 1),
    };
    let mut zero = false;
    let mut multiple = false;
    let mut suffix = std::ffi::OsStr::new("");
    for option in parsed.options {
        match option.name {
            "multiple" => multiple = true,
            "suffix" => {
                multiple = true;
                suffix = option.value.unwrap();
            }
            "zero" => zero = true,
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let mut paths = parsed.operands.as_slice();
    if !multiple {
        if let Some(extra) = paths.get(2) {
            return diag.usage(
                format!(
                    "extra operand {}",
                    String::from_utf8(
                        bu_quote::Style::Locale.quote_bytes(extra.as_encoded_bytes())
                    )
                    .expect("locale quoting escapes invalid bytes")
                ),
                1,
            );
        }
        if paths.len() == 2 {
            suffix = paths[1];
            paths = &paths[..1];
        }
    }
    diag.finish(
        bu_io::stdout(|out| {
            for path in paths {
                out.write_all(component(path.as_bytes(), suffix.as_bytes()))?;
                out.write_all(if zero { b"\0" } else { b"\n" })?;
            }
            Ok(())
        }),
        0,
    )
}
