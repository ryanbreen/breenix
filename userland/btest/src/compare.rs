use bu_case::{first_difference, normalize_stderr, Case, Goldens};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

pub(super) fn check(
    case: &Case,
    binary: &Path,
    scratch: &Path,
    mut goldens: Goldens,
    status: ExitStatus,
    out: &[u8],
    err: &[u8],
) -> Result<Option<String>, String> {
    let status = match status.code() {
        Some(code) => code.to_string(),
        None => format!("signal:{}", status.signal().ok_or("unknown exit status")?),
    };
    let diagnostic = match &case.fuzz {
        Some(spec) => spec.check(&status, err)?,
        None => err,
    };
    let err = normalize_stderr(diagnostic, binary);
    if case.env.contains_key("BTEST_TIME") {
        goldens.out = times(&goldens.out, out)?;
        goldens.err = times(&goldens.err, &err)?;
    }
    if let Some(diff) = first_difference(
        &goldens.out,
        out,
        &goldens.err,
        &err,
        &goldens.status,
        &status,
    ) {
        return Ok(Some(diff));
    }
    goldens.compare_tree(case, scratch)
}

/// Expand only explicitly requested numeric fields. Delimiters and
/// surrounding bytes must still compare exactly.
fn times(expected: &[u8], actual: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut rest = expected;
    while let Some(n) = rest.windows(6).position(|w| w == b"{time}") {
        out.extend_from_slice(&rest[..n]);
        let value = actual.get(out.len()..).unwrap_or_default();
        let digits = |s: &[u8]| s.iter().take_while(|v| v.is_ascii_digit()).count();
        let mut len = digits(value);
        if len == 0 {
            return Err("expected unsigned time".into());
        }
        if value.get(len) == Some(&b'.') && value.get(len + 1).is_some_and(u8::is_ascii_digit) {
            len += 1 + digits(&value[len + 1..]);
        }
        out.extend_from_slice(&value[..len]);
        rest = &rest[n + 6..];
    }
    out.extend_from_slice(rest);
    Ok(out)
}
