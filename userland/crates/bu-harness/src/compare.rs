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
    // mandb and catman name each hierarchy by its absolute path. bcapture's
    // unprivileged account works in one of these two directories.
    if binary.ends_with("mandb") || binary.ends_with("catman") {
        for directory in ["/tmp/pages", "/tmp/index"] {
            for text in [&mut goldens.out, &mut goldens.err] {
                replace(text, directory.as_bytes(), scratch.as_os_str().as_encoded_bytes());
            }
        }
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
/// `{hex:N}` accepts N lowercase hexadecimal digits, so a UUID's golden is its
/// five `{hex:N}` fields between literal hyphens and fixed digits.
/// A golden may hold several, as the fields of a UUID do; each takes the
/// bytes at its own place, and the tree names the first `{random:N}`.
fn random(goldens: &mut Goldens, actual: &[u8]) -> Result<(), String> {
    const RANDOM: &[u8] = b"{random:";
    const HEX: &[u8] = b"{hex:";
    let opens = |w: &[u8]| w.starts_with(RANDOM) || w.starts_with(HEX);
    let mut first = None;
    let mut from = 0;
    while let Some(n) = (from..goldens.out.len()).position(|i| opens(&goldens.out[i..])) {
        let at = from + n;
        let hex = goldens.out[at..].starts_with(HEX);
        let open = if hex { HEX.len() } else { RANDOM.len() };
        let tail = &goldens.out[at + open..];
        let digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
        let count: usize = std::str::from_utf8(&tail[..digits])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0 && tail.get(digits) == Some(&b'}'))
            .ok_or(if hex {
                "invalid {hex:N} in golden"
            } else {
                "invalid {random:N} in golden"
            })?;
        let field = actual.get(at..).and_then(|s| s.get(..count));
        let name = if hex {
            field
                .filter(|s| s.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
                .ok_or("expected lowercase hexadecimal digits")?
        } else {
            field
                .filter(|s| s.iter().all(u8::is_ascii_alphanumeric) && s.iter().any(|&b| b != b'X'))
                .ok_or("expected a random name")?
        }
        .to_vec();
        goldens
            .out
            .splice(at..at + open + digits + 1, name.iter().copied());
        from = at + count;
        if !hex {
            first.get_or_insert(name);
        }
    }
    if let (Some(name), Some(tree)) = (first, &mut goldens.tree) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn goldens(out: &[u8]) -> Goldens {
        Goldens {
            tree: None,
            out: out.to_vec(),
            err: Vec::new(),
            status: "0".into(),
        }
    }

    #[test]
    fn every_random_field_takes_its_own_bytes() {
        let pattern = b"{random:8}-{random:4}-4{random:3}-{random:4}-{random:12}\n";
        let uuid = b"ecf3b67b-9c82-48b7-9cb5-107f9e5bdcdf\n";
        let mut g = goldens(pattern);
        random(&mut g, uuid).unwrap();
        assert_eq!(g.out, uuid);
        // The fixed version digit still has to match.
        let mut g = goldens(pattern);
        random(&mut g, b"ecf3b67b-9c82-18b7-9cb5-107f9e5bdcdf\n").unwrap();
        assert_ne!(g.out, b"ecf3b67b-9c82-18b7-9cb5-107f9e5bdcdf\n");
        // A separator in place of a field's byte is not a random name.
        let mut g = goldens(pattern);
        assert!(random(&mut g, b"ecf3b67b-9c8--48b7-9cb5-107f9e5bdcdf\n").is_err());
    }

    #[test]
    fn uuid_fields_take_only_hex_digits() {
        let pattern = b"{hex:8}-{hex:4}-4{hex:3}-{hex:4}-{hex:12}\n";
        let uuid = b"ecf3b67b-9c82-48b7-9cb5-107f9e5bdcdf\n";
        let mut g = goldens(pattern);
        random(&mut g, uuid).unwrap();
        assert_eq!(g.out, uuid);
        // A letter past f, or an uppercase digit, is not part of a UUID.
        for wrong in [
            &b"ecf3b67g-9c82-48b7-9cb5-107f9e5bdcdf\n"[..],
            b"ecf3b67b-9c82-48b7-9cb5-107f9e5bdcdZ\n",
            b"ECF3B67B-9c82-48b7-9cb5-107f9e5bdcdf\n",
            b"ecf3b67b-9c8--48b7-9cb5-107f9e5bdcdf\n",
        ] {
            let mut g = goldens(pattern);
            assert!(random(&mut g, wrong).is_err(), "{wrong:?}");
        }
        // The hyphens and fixed digits between the fields still have to match.
        let mut g = goldens(pattern);
        random(&mut g, b"ecf3b67b09c82048b709cb50107f9e5bdcdf\n").unwrap();
        assert_ne!(g.out, b"ecf3b67b09c82048b709cb50107f9e5bdcdf\n");
    }
}
