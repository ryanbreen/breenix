#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: pwd [OPTION]...
Print the absolute path of this working directory.
  -L, --logical        Prefer a valid PWD, retaining symbolic links
  -P, --physical       Resolve links (default unless POSIXLY_CORRECT is set)
      --help           Show usage
      --version        Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("logical", Some('L'), Arg::Flag),
    Spec::new("physical", Some('P'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn logical_path() -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let path = std::env::var_os("PWD")?;
    if !path.as_encoded_bytes().starts_with(b"/")
        || path
            .as_encoded_bytes()
            .split(|&b| b == b'/')
            .any(|s| matches!(s, b"." | b".."))
    {
        return None;
    }
    let named = std::fs::metadata(&path).ok()?;
    let here = std::fs::metadata(".").ok()?;
    ((named.dev(), named.ino()) == (here.dev(), here.ino())).then(|| path.into())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("pwd");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(value) => value,
        Err(e) => return diag.usage(e, 1),
    };
    let mut logical = std::env::var_os("POSIXLY_CORRECT").is_some();
    for option in parsed.options {
        match option.name {
            "physical" => logical = false,
            "logical" => logical = true,
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => unreachable!(),
        }
    }
    if !parsed.operands.is_empty() {
        diag.error("ignoring non-option arguments", 0);
    }
    diag.finish(
        bu_io::stdout(|out| {
            let path = match logical.then(logical_path).flatten() {
                Some(path) => path,
                None => std::env::current_dir()?.canonicalize()?,
            };
            out.write_all(path.as_os_str().as_encoded_bytes())?;
            out.write_all(b"\n")
        }),
        0,
    )
}
