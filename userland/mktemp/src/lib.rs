#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;
const HELP: &str = "Usage: mktemp [OPTION]... [TEMPLATE]
Create a private file by replacing the final run of at least three Xs.
  -d --directory  Create a directory   -u --dry-run  Only suggest a name
  -q --quiet  Suppress creation errors   --suffix=TEXT  Append TEXT
  -p DIR --tmpdir[=DIR]  Place below DIR or TMPDIR
  -t  Use a single name under TMPDIR
  --help  Show usage
  --version  Show the release
";
const OPTIONS: &[Spec] = &[
    Spec::new("directory", Some('d'), Arg::Flag),
    Spec::new("dry-run", Some('u'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("suffix", None, Arg::Required),
    Spec::new("tmpdir", None, Arg::Optional),
    Spec::new("", Some('p'), Arg::Required),
    Spec::new("", Some('t'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let name = "mktemp";
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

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

    use std::{
        env, fs,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
    };
    let mut dir = false;
    let mut dry = false;
    let mut quiet = false;
    let mut legacy = false;
    let mut suffix = None;
    let mut parent = None;
    for o in parsed.options {
        match o.name {
            "directory" => dir = true,
            "dry-run" => dry = true,
            "quiet" => quiet = true,
            "suffix" => suffix = o.value,
            "" if o.value.is_none() => legacy = true,
            "" | "tmpdir" => parent = Some(o.value.unwrap_or_default()),
            _ => {}
        }
    }
    if files.len() > 1 {
        return diag.usage("too many templates", 1);
    }
    let template = files
        .first()
        .map_or(b"tmp.XXXXXXXXXX".as_slice(), |v| v.as_bytes());
    let q = bu_quote::locale(std::ffi::OsStr::from_bytes(template));
    if suffix.is_some() && !template.ends_with(b"X") {
        return diag.error(format!("with --suffix, template {q} must end in X"), 1);
    }
    let end = template
        .iter()
        .rposition(|&v| v == b'X')
        .map_or(0, |i| i + 1);
    let prefix = &template[..template[..end]
        .iter()
        .rposition(|&v| v != b'X')
        .map_or(0, |i| i + 1)];
    let count = end - prefix.len();
    if count < 3 {
        return diag.error(format!("too few X's in template {q}"), 1);
    }
    let suffix = suffix.map_or(&template[end..], OsStrExt::as_bytes);
    if suffix.contains(&b'/') {
        return diag.error("invalid suffix, contains directory separator", 1);
    }
    let mut base = PathBuf::new();
    if legacy || parent.is_some() || files.is_empty() {
        if legacy && template.contains(&b'/') {
            return diag.error(
                format!("invalid template, {q}, contains directory separator"),
                1,
            );
        }
        if template.starts_with(b"/") {
            return diag.error(
                format!("invalid template, {q}; with --tmpdir, it may not be absolute"),
                1,
            );
        }
        let tmp = env::var_os("TMPDIR").filter(|s| !s.is_empty());
        let requested = parent.filter(|p| !p.is_empty()).map(|p| p.to_owned());
        base = if legacy {
            tmp.or(requested)
        } else {
            requested.or(tmp)
        }
        .unwrap_or_else(|| "/tmp".into())
        .into();
    }
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut token = String::with_capacity(count);
    let mut random = [0u8; 64];
    while token.len() < count {
        let n = match bu_sys::random_bytes(&mut random) {
            Ok(0) | Err(_) => return diag.error("cannot obtain random bytes", 1),
            Ok(n) => n,
        };
        // Only use complete groups of alphabet indices for an even distribution.
        for &byte in &random[..n] {
            if usize::from(byte) < 256 / LETTERS.len() * LETTERS.len() {
                token.push(LETTERS[usize::from(byte) % LETTERS.len()] as char);
                if token.len() == count {
                    break;
                }
            }
        }
    }
    let path = base.join(std::ffi::OsStr::from_bytes(
        &[prefix, token.as_bytes(), suffix].concat(),
    ));
    let result = if dry {
        if path.symlink_metadata().is_ok() {
            Err(std::io::ErrorKind::AlreadyExists.into())
        } else {
            Ok(())
        }
    } else if dir {
        fs::DirBuilder::new().mode(0o700).create(&path)
    } else {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map(drop)
    };
    match result {
        Ok(()) => diag.finish(
            bu_io::stdout(|out| {
                use std::io::Write;
                out.write_all(path.as_os_str().as_bytes())?;
                out.write_all(b"\n")
            }),
            0,
        ),
        Err(_) if quiet => ExitCode::FAILURE,
        Err(e) => {
            let kind = if dir { "directory" } else { "file" };
            diag.error(
                format!(
                    "failed to create {kind} via template {q}: {}",
                    bu_diag::file_error(&e)
                ),
                1,
            )
        }
    }
}
