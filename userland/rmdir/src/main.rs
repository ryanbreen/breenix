use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
const HELP: &str = "Usage: rmdir [OPTION]... DIRECTORY...
Remove empty directories.
  -p --parents  Continue up the path   -v --verbose  Report each attempt
  --ignore-fail-on-non-empty  Accept directories with contents
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("parents", Some('p'), Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("ignore-fail-on-non-empty", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
fn main() -> ExitCode {
    let name = "rmdir";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let files = parsed.operands;

    if files.is_empty() {
        return diag.usage("missing operand", 1);
    }
    let has = |s| parsed.options.iter().any(|o| o.name == s);
    let mut reports = bu_diag::Reports::default();
    let mut status = ExitCode::SUCCESS;
    for path in files {
        for (i, p) in std::path::Path::new(path).ancestors().enumerate() {
            if i > 0 && (!has("parents") || p.as_os_str().is_empty()) {
                break;
            }
            let q = bu_quote::diagnostic(p);
            if has("verbose") {
                reports.line(format_args!("rmdir: removing directory, {q}"))
            }
            if let Err(e) = std::fs::remove_dir(p) {
                let nonempty = e.kind() == std::io::ErrorKind::DirectoryNotEmpty
                    || e.raw_os_error() == Some(39);
                if !(nonempty && has("ignore-fail-on-non-empty")) {
                    let reason = if p
                        .as_os_str()
                        .as_bytes()
                        .strip_suffix(b"/")
                        .is_some_and(|b| {
                            std::path::Path::new(std::ffi::OsStr::from_bytes(b)).is_symlink()
                        }) {
                        "Symbolic link not followed".to_owned()
                    } else if nonempty {
                        "Directory not empty".to_owned()
                    } else {
                        bu_diag::file_error(&e)
                    };
                    let kind = if i == 0 { "" } else { "directory " };
                    status = diag.error(format!("failed to remove {kind}{q}: {reason}"), 1)
                }
                break;
            }
        }
    }
    reports.finish(&diag, status)
}
