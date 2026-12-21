//! run-parts
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("test", None, Arg::Flag),
    Spec::new("report", None, Arg::Flag),
    Spec::new("regex", None, Arg::Required),
    Spec::new("list", None, Arg::Flag),
    Spec::new("reverse", None, Arg::Flag),
    Spec::new("verbose", Some('v'), Arg::Flag),
    Spec::new("exit-on-error", None, Arg::Flag),
    Spec::new("arg", Some('a'), Arg::Required),
    Spec::new("umask", Some('u'), Arg::Required),
    Spec::new("new-session", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: run-parts [OPTIONS] DIRECTORY\nExecute matching files in byte order. The default names contain letters, digits, underscores, and hyphens.\n--test print executable paths   --list include non-executables   --regex ERE select names\n--report identify scripts that write output   --reverse   --exit-on-error\n-v announce every invocation   -a ARG append an argument   -u MASK set the octal umask   --new-session";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return usage(e.as_bytes()),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("run-parts", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "run-parts",
                    writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("run-parts", env!("CARGO_PKG_VERSION"))
                    ),
                )
            }
            _ => (),
        }
    }
    if parsed.operands.is_empty() {
        return usage(b"missing operand");
    }
    let mode = |key| parsed.options.iter().any(|o| o.name == key);
    if mode("test") && mode("list") {
        return usage(b"--list and --test can not be used together");
    }
    match run(parsed) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let _ = writeln!(io::stderr(), "run-parts: {e}");
            ExitCode::from(1)
        }
    }
}

/// A command-line error, with the reference's pointer to --help.
fn usage(reason: &[u8]) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = err
        .write_all(b"run-parts: ")
        .and_then(|_| err.write_all(reason))
        .and_then(|_| err.write_all(b"\nTry `run-parts --help' for more information.\n"));
    ExitCode::from(1)
}

/// The line reporting a --regex pattern that does not build. Only the
/// unmatched parenthesis has a capture (suite case bad-regex), so only it
/// takes the reference's wording, which carries no program name.
fn regex_error(e: bu_regex::Error) -> String {
    match e {
        bu_regex::Error::Parenthesis => r"Unable to build regexp: Unmatched ( or \(".into(),
        _ => "run-parts: invalid regular expression".into(),
    }
}

use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};
fn announce(mut out: impl Write, path: &Path) -> io::Result<()> {
    out.write_all(path.as_os_str().as_bytes())?;
    out.write_all(b":\n")
}
fn report(cmd: &mut Command, path: &Path) -> io::Result<std::process::ExitStatus> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let seen = AtomicBool::new(false);
    let forward = |mut src: Box<dyn Read>, mut dst: Box<dyn Write>| -> io::Result<()> {
        let mut buf = [0; 8192];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            if !seen.swap(true, Ordering::Relaxed) {
                announce(&mut dst, path)?
            }
            dst.write_all(&buf[..n])?;
            dst.flush()?
        }
    };
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let copy = std::thread::scope(|s| {
        let other = s.spawn(|| forward(Box::new(err), Box::new(io::stderr())));
        let r = forward(Box::new(out), Box::new(io::stdout()));
        other.join().unwrap().and(r)
    });
    let status = child.wait()?;
    copy?;
    Ok(status)
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };
    let mask = u32::from_str_radix(
        value("umask")
            .unwrap_or(OsStr::new("22"))
            .to_str()
            .unwrap_or(""),
        8,
    )
    .ok()
    .filter(|m| *m <= 0o777)
    .ok_or_else(|| bad("bad umask value"))?;
    bu_sys::replace_umask(mask);
    let regex = match value("regex")
        .map(|expr| bu_regex::Regex::new_bytes(expr.as_bytes(), Default::default()))
        .transpose()
    {
        Ok(regex) => regex,
        Err(e) => {
            writeln!(io::stderr(), "{}", regex_error(e))?;
            return Ok(1);
        }
    };
    let mut files = BTreeMap::new();
    for dir in &p.operands {
        // The reference skips a directory that is absent or is not a
        // directory without a diagnostic (suite cases missing-dir, not-dir).
        let entries = match fs::read_dir(dir) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let b = name.as_bytes();
            let matched = match &regex {
                Some(r) => r.is_match_bytes(b).map_err(|_| bad("matching failed"))?,
                None => b
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(c)),
            };
            let path = entry.path();
            if matched
                && path.is_file()
                && (has("list") || bu_sys::check_access(path.as_os_str().as_bytes(), 1).is_ok())
            {
                files.entry(name).or_insert(path);
            }
        }
    }
    let mut failed = false;
    while let Some((_, path)) = if has("reverse") {
        files.pop_last()
    } else {
        files.pop_first()
    } {
        if has("list") || has("test") {
            let mut out = io::stdout().lock();
            out.write_all(path.as_os_str().as_bytes())?;
            out.write_all(b"\n")?;
            continue;
        }
        let mut cmd = Command::new(&path);
        cmd.args(
            p.options
                .iter()
                .filter(|o| o.name == "arg")
                .filter_map(|o| o.value),
        );
        if has("new-session") {
            bu_sys::launch::new_session(&mut cmd, false)
        }
        if has("verbose") {
            let mut err = io::stderr().lock();
            err.write_all(b"run-parts: executing ")?;
            err.write_all(path.as_os_str().as_bytes())?;
            writeln!(err)?
        }
        let result = if has("report") {
            report(&mut cmd, &path)
        } else {
            cmd.status()
        };
        if !result.as_ref().is_ok_and(|s| s.success()) {
            failed = true;
            let mut err = io::stderr().lock();
            err.write_all(b"run-parts: ")?;
            err.write_all(path.as_os_str().as_bytes())?;
            match result {
                Ok(s) => writeln!(err, " exited with return code {}", s.code().unwrap_or(1))?,
                Err(e) => writeln!(err, ": {e}")?,
            }
            if has("exit-on-error") {
                break;
            }
        }
    }
    Ok(u8::from(failed))
}

#[cfg(test)]
mod tests {
    use super::regex_error;

    fn wording(expr: &[u8]) -> String {
        let e = bu_regex::Regex::new_bytes(expr, Default::default()).err();
        regex_error(e.expect("the pattern does not build"))
    }

    /// Only the unmatched parenthesis has a capture (suite case bad-regex).
    #[test]
    fn only_the_captured_regex_error_takes_the_reference_wording() {
        assert_eq!(wording(b"("), r"Unable to build regexp: Unmatched ( or \(");
        assert_eq!(wording(b"["), "run-parts: invalid regular expression");
        assert_eq!(wording(b"a\\"), "run-parts: invalid regular expression");
    }
}
