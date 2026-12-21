use bu_case::{first_difference, normalize_stderr, Case, Goldens};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

pub fn check(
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
    // Drain stdout normally so a variable-length map cannot trigger SIGPIPE.
    // Compare whole lines, including their terminators, after fixture expansion.
    let out = if let Some(lines) = case.env.get("BTEST_STDOUT_LINES") {
        // Column widths and optional counters vary by process and kernel.
        // Both Linux and Breenix expose these fields only in the -XX view.
        if case.id == "all-fields" && binary.ends_with("pmap") {
            let heading = out.split(|&b| b == b'\n').nth(1).unwrap_or_default();
            for field in ["Shared_Clean", "VmFlags"] {
                if !heading
                    .split(u8::is_ascii_whitespace)
                    .any(|w| w == field.as_bytes())
                {
                    return Ok(Some(format!("pmap -XX heading lacks {field}")));
                }
            }
        }
        let count = lines
            .to_str()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .ok_or("invalid stdout line count")?;
        let end = |bytes: &[u8]| {
            bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .nth(count - 1)
                .map(|(i, _)| i + 1)
        };
        if end(&goldens.out) != Some(goldens.out.len()) {
            return Err("wrong number of golden lines".into());
        }
        &out[..end(out).unwrap_or(out.len())]
    } else {
        out
    };
    let diagnostic = match &case.fuzz {
        Some(spec) => spec.check(&status, err)?,
        None => err,
    };
    let err = normalize_stderr(diagnostic, binary);
    if case.env.contains_key("LOOPBACK_PEER") {
        for (key, address) in [
            ("{loopback}", std::net::Ipv4Addr::LOCALHOST),
            ("{wildcard}", std::net::Ipv4Addr::UNSPECIFIED),
        ] {
            replace(
                &mut goldens.out,
                key.as_bytes(),
                address.to_string().as_bytes(),
            );
        }
    }
    // These commands print canonical paths. Require the exact case root
    // in place of the capture container's private working directory.
    if binary.ends_with("partprobe") || binary.ends_with("mount") {
        replace(&mut goldens.out, b"/work/", &{
            let mut path = scratch.as_os_str().as_encoded_bytes().to_vec();
            path.push(b'/');
            path
        });
    }
    random(&mut goldens, out)?;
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

/// Fill `{uname:X}` with the system field that uname(1) prints for `-X`.
/// The golden fixes which fields appear, their order, and the separators.
pub fn system(
    text: &mut Vec<u8>,
    query: impl Fn(char) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let short = b"{uname:short}";
    if text.windows(short.len()).any(|s| s == short) {
        let node = query('n')?;
        replace(
            text,
            short,
            node.split(|b| *b == b'.').next().unwrap_or_default(),
        );
    }
    for field in ['s', 'n', 'r', 'v', 'm'] {
        let key = format!("{{uname:{field}}}");
        if text.windows(key.len()).any(|w| w == key.as_bytes()) {
            replace(text, key.as_bytes(), &query(field)?);
        }
    }
    Ok(())
}

pub fn gateway(text: &mut Vec<u8>, ip: std::net::Ipv4Addr) {
    replace(text, b"{gateway}", ip.to_string().as_bytes());
}

fn replace(text: &mut Vec<u8>, key: &[u8], value: &[u8]) {
    let mut at = 0;
    while let Some(n) = text[at..].windows(key.len()).position(|w| w == key) {
        at += n;
        text.splice(at..at + key.len(), value.iter().copied());
        at += value.len();
    }
}

/// `{random:N}` in stdout accepts the N letters or digits that mktemp(1)
/// chose. `{random}` in the tree then requires the file of that name.
fn random(goldens: &mut Goldens, actual: &[u8]) -> Result<(), String> {
    const OPEN: &[u8] = b"{random:";
    let Some(at) = goldens.out.windows(OPEN.len()).position(|w| w == OPEN) else {
        return Ok(());
    };
    let tail = &goldens.out[at + OPEN.len()..];
    let digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
    let count: usize = std::str::from_utf8(&tail[..digits])
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0 && tail.get(digits) == Some(&b'}'))
        .ok_or("invalid {random:N} in golden")?;
    let name = actual
        .get(at..)
        .and_then(|s| s.get(..count))
        .filter(|s| s.iter().all(u8::is_ascii_alphanumeric) && s.iter().any(|&b| b != b'X'))
        .ok_or("expected a random name")?;
    goldens
        .out
        .splice(at..at + OPEN.len() + digits + 1, name.iter().copied());
    if let Some(tree) = &mut goldens.tree {
        let hex: String = name.iter().map(|b| format!("{b:02x}")).collect();
        replace(tree, b"{random}", hex.as_bytes());
    }
    Ok(())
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
