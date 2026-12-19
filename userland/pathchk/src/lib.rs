//! pathchk(1) — check path names and portability.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: pathchk [OPTION]... NAME...
Check each name against the local file system unless portable limits are requested.
  -p  Require portable characters, 14-byte components, and paths shorter than 256 bytes.
  -P  Reject empty names and components starting with a dash.
  --portability  Apply both sets of portable checks.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::short_only("p", 'p'),
    Spec::short_only("P", 'P'),
    Spec::new("portability", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("pathchk");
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
        return diag.usage("missing operand", 1);
    }
    let has = |key| {
        parsed
            .options
            .iter()
            .any(|v| v.name == key || v.name == "portability")
    };
    let mut failed = false;
    for name in parsed.operands {
        if let Err(msg) = check(name, has("p"), has("P")) {
            diag.error(msg, 1);
            failed = true;
        }
    }
    ExitCode::from(u8::from(failed))
}
use bu_bytes::ByteSlice;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
fn check(name: &OsStr, portable: bool, strict: bool) -> Result<(), String> {
    let bytes = name.as_bytes();
    let parts = bytes.split(|&b| b == b'/');
    if (portable || strict) && name.is_empty() {
        return Err("empty file name".into());
    }
    if strict && parts.clone().any(|s| s.starts_with(b"-")) {
        return Err(format!(
            "leading '-' in a component of file name {}",
            bu_quote::diagnostic(name)
        ));
    }
    if portable {
        if let Some((i, u)) = bytes.unit_indices().find(|(_, u)| {
            !u.scalar()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
        }) {
            let bad = OsStr::from_bytes(&bytes[i..i + u.width()]);
            return Err(format!(
                "non-portable character {} in file name {}",
                bu_quote::locale(bad),
                bu_quote::diagnostic(name)
            ));
        }
    } else {
        match std::fs::metadata(name) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !name.is_empty() => {}
            Err(e) => {
                return Err(format!(
                    "{}: {}",
                    bu_diag::input_name(name),
                    bu_diag::file_error(&e)
                ))
            }
        }
    }
    let mut root = if bytes.starts_with(b"/") {
        Path::new("/")
    } else {
        Path::new(".")
    }
    .to_path_buf();
    let limit = |key, base: &Path, minimum| {
        if portable {
            minimum
        } else {
            bu_sys::configuration::path(key, base)
                .ok()
                .flatten()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(usize::MAX)
        }
    };
    let max = limit(4, &root, 256);
    if bytes.len() >= max {
        return Err(format!(
            "limit {} exceeded by length {} of file name {}",
            max.saturating_sub(1),
            bytes.len(),
            bu_quote::locale(name)
        ));
    }
    let mut max = limit(3, &root, 14);
    let mut existing = !portable;
    for part in parts.filter(|s| !s.is_empty()) {
        let component = OsStr::from_bytes(part);
        if part.len() > max {
            return Err(format!(
                "limit {max} exceeded by length {} of file name component {}",
                part.len(),
                bu_quote::locale(component)
            ));
        }
        if existing {
            root.push(component);
            existing = root.is_dir();
            if existing {
                max = limit(3, &root, 14);
            }
        }
    }
    Ok(())
}
