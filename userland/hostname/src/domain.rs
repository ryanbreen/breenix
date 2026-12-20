use super::*;
use std::ffi::OsString;
pub fn nis(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(
        &[
            Spec::new("file", Some('F'), Arg::Required),
            Spec::new("verbose", Some('v'), Arg::Flag),
            Spec::new("help", Some('h'), Arg::Flag),
            Spec::new("version", Some('V'), Arg::Flag),
        ],
        &args,
    ) {
        Ok(p) => p,
        Err(e) => return Diagnostics(name).usage_os(&e, 1),
    };
    let mut file = None;
    let mut verbose = false;
    for opt in p.options {
        match opt.name {
            "file" => file = opt.value,
            "verbose" => verbose = true,
            "help" => {
                let help = "Read the NIS domain or set it from NAME or the first name in FILE.";
                return bu_sys::finish(
                    name,
                    writeln!(io::stdout(), "Usage: {name} [-v] [-F FILE | NAME]\n{help}"),
                );
            }
            "version" => return Diagnostics(name).version(version, 0),
            _ => unreachable!(),
        }
    }
    let value = match (file, p.operands.as_slice()) {
        (Some(path), []) => match from_file(path, false) {
            Ok(v) => v,
            Err(e) => {
                let mut err = io::stderr().lock();
                let _ = write!(err, "{name}: ");
                let _ = err.write_all(path.as_bytes());
                let _ = writeln!(err, ": {}", bu_diag::file_error(&e));
                return ExitCode::FAILURE;
            }
        },
        (None, [s]) => Some(s.as_bytes().to_vec()),
        (None, []) => None,
        _ => return Diagnostics(name).error("expected one name or file", 1),
    };
    bu_sys::finish(
        name,
        (|| {
            let mut err = io::stderr().lock();
            if let Some(value) = value {
                if verbose {
                    err.write_all(b"Setting domainname to \x60")?;
                    err.write_all(&value)?;
                    writeln!(err, "'")?
                }
                bu_sys::nis::set(&value)
            } else {
                let value = bu_sys::nis::get()?;
                if verbose {
                    err.write_all(b"getdomainname()=\x60")?;
                    err.write_all(&value)?;
                    writeln!(err, "'")?
                }
                let mut out = io::stdout().lock();
                out.write_all(&value)?;
                writeln!(out)
            }
        })(),
    )
}
