use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: dirname [OPTION]... NAME...
Print the directory part of each path. A bare name gives a dot.
  -z, --zero           Separate records with NUL
      --help           Show usage
      --version        Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn directory(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((parent, _)) => match parent.trim_end_matches('/') {
            "" => "/",
            dir => dir,
        },
        None if path.starts_with('/') => "/",
        None => ".",
    }
}

fn main() -> ExitCode {
    let diag = Diagnostics("dirname");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(value) => value,
        Err(e) => return diag.usage(e, 1),
    };
    let mut zero = false;

    for option in parsed.options {
        match option.name {
            "zero" => zero = true,
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let paths = &parsed.operands;
    diag.finish(
        bu_io::stdout(|out| {
            for path in paths {
                out.write_all(directory(path).as_bytes())?;
                out.write_all(if zero { b"\0" } else { b"\n" })?;
            }
            Ok(())
        }),
        0,
    )
}
