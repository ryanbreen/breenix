//! zforce(1) — restore missing gzip suffixes.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: zforce FILE...
Append .gz to gzip files with missing suffixes. Leave ordinary files and
recognized gzip names alone. An existing destination is never overwritten.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("zforce");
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

    if parsed.operands.is_empty() {
        return diag.usage("missing file operand", 1);
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for name in parsed.operands {
            match restore(Path::new(name)) {
                Ok(Some(dst)) => {
                    out.write_all(name.as_bytes())?;
                    out.write_all(b" -- replaced with ")?;
                    out.write_all(dst.as_bytes())?;
                    writeln!(out)?;
                }
                Ok(None) => {}
                Err(e) => {
                    diag.operand(name, bu_diag::file_error(&e));
                    failed = true;
                }
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};
fn restore(path: &Path) -> io::Result<Option<OsString>> {
    let name = path.file_name().unwrap_or_default().as_bytes();
    if [b".gz".as_slice(), b".tgz", b".taz", b"-gz", b"-z", b".z", b"_z"]
        .iter()
        .any(|s| {
            name.get(name.len().saturating_sub(s.len())..)
                .is_some_and(|end| end.eq_ignore_ascii_case(s))
        })
    {
        return Ok(None);
    }
    if !path.symlink_metadata()?.is_file() {
        return Ok(None);
    }
    let mut magic = [0; 2];
    match fs::File::open(path)?.read_exact(&mut magic) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    if magic != [31, 139] {
        return Ok(None);
    }
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let limit = bu_sys::configuration::path(3, dir)?
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(usize::MAX);
    let mut base = OsStr::from_bytes(&name[..name.len().min(limit.saturating_sub(3))]).to_owned();
    base.push(".gz");
    let dst = path.with_file_name(base).into_os_string();
    fs::hard_link(path, &dst)?;
    fs::remove_file(path)?;
    Ok(Some(dst))
}
