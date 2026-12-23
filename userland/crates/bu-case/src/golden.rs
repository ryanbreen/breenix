use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub const MAX_OUTPUT: usize = 1024 * 1024;

pub struct Goldens {
    pub tree: Option<Vec<u8>>,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
    pub status: String,
}

impl Goldens {
    pub fn for_case(suite: &Path, case: &crate::Case) -> Result<Self, String> {
        let mut golden = Self::load(suite, &case.id)?;
        if !case.tree.is_empty() {
            let path = suite.join("golden").join(format!("{}.tree", case.id));
            golden.tree = Some(read_output(&path).map_err(|e| format!("{}: {e}", path.display()))?);
        }
        Ok(golden)
    }

    pub fn compare_tree(&self, case: &crate::Case, root: &Path) -> Result<Option<String>, String> {
        if let Some(expected) = &self.tree {
            let actual = case
                .record_tree(root)
                .map_err(|e| format!("output tree: {e}"))?;
            return Ok((*expected != actual).then(|| diff("tree", expected, &actual)));
        }
        Ok(None)
    }

    pub fn load(suite: &Path, case: &str) -> Result<Self, String> {
        let read = |extension| {
            let path = suite.join("golden").join(format!("{case}.{extension}"));
            read_output(&path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let out = expand_versions(suite, read("out")?)?;
        let err = expand_versions(suite, read("err")?)?;
        let raw_status = read("status")?;
        let status = std::str::from_utf8(&raw_status)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .filter(|status| valid_status(status))
            .ok_or_else(|| {
                format!("{case}: expected an exit code or signal:N followed by a newline")
            })?;
        Ok(Self {
            tree: None,
            out,
            err,
            status: status.into(),
        })
    }
}

/// Replace each `{version:PACKAGE}` with the version in that package's manifest.
/// Packages sit beside the one that holds the suite, two levels up.
pub fn expand_versions(suite: &Path, text: Vec<u8>) -> Result<Vec<u8>, String> {
    const OPEN: &[u8] = b"{version:";
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_slice();
    while let Some(at) = rest.windows(OPEN.len()).position(|w| w == OPEN) {
        out.extend_from_slice(&rest[..at]);
        let tail = &rest[at + OPEN.len()..];
        let name = tail
            .split(|&b| b == b'}')
            .next()
            .filter(|name| name.len() < tail.len())
            .and_then(|name| std::str::from_utf8(name).ok())
            .filter(|name| crate::package_name(name))
            .ok_or("golden names an invalid package in {version:}")?;
        out.extend_from_slice(package_version(suite, name)?.as_bytes());
        rest = &tail[name.len() + 1..];
    }
    out.extend_from_slice(rest);
    Ok(out)
}

fn package_version(suite: &Path, name: &str) -> Result<String, String> {
    let path = suite.join("../..").join(name).join("Cargo.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    text.lines()
        .skip_while(|line| line.trim() != "[package]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .map(Into::into)
        .ok_or_else(|| format!("{}: no package version", path.display()))
}

fn valid_status(status: &str) -> bool {
    let number = |value: &str| value.parse::<u8>().ok().filter(|n| n.to_string() == value);
    if let Some(signal) = status.strip_prefix("signal:") {
        return number(signal).is_some_and(|n| n > 0);
    }
    number(status).is_some()
}

fn read_output(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_OUTPUT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "golden exceeds 1 MiB",
        ));
    }
    Ok(bytes)
}

pub fn first_difference(
    expected_out: &[u8],
    actual_out: &[u8],
    expected_err: &[u8],
    actual_err: &[u8],
    expected_status: &str,
    actual_status: &str,
) -> Option<String> {
    let status_expected = format!("{expected_status}\n");
    let status_actual = format!("{actual_status}\n");
    let difference = [
        ("out", expected_out, actual_out),
        ("err", expected_err, actual_err),
        (
            "status",
            status_expected.as_bytes(),
            status_actual.as_bytes(),
        ),
    ]
    .into_iter()
    .find(|(_, want, got)| want != got)
    .map(|(stream, want, got)| diff(stream, want, got));
    difference
}

fn diff(stream: &str, want: &[u8], got: &[u8]) -> String {
    let mut diff = format!("--- expected.{stream}\n+++ actual.{stream}\n");
    let (Ok(want), Ok(got)) = (std::str::from_utf8(want), std::str::from_utf8(got)) else {
        let offset = want.iter().zip(got).take_while(|(a, b)| a == b).count();
        let end = offset + 16;
        let _ = writeln!(
            diff,
            "Binary mismatch at byte {offset}\n-{:02x?}\n+{:02x?}",
            &want[offset..want.len().min(end)],
            &got[offset..got.len().min(end)]
        );
        return diff;
    };
    let want: Vec<_> = want.split_inclusive('\n').collect();
    let got: Vec<_> = got.split_inclusive('\n').collect();
    let prefix = want.iter().zip(&got).take_while(|(a, b)| a == b).count();
    let suffix = want[prefix..]
        .iter()
        .rev()
        .zip(got[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = prefix.saturating_sub(2);
    let trailing = suffix.min(2);
    let old_end = want.len() - suffix;
    let new_end = got.len() - suffix;
    let old_range = range(start, old_end + trailing - start);
    let new_range = range(start, new_end + trailing - start);
    let _ = writeln!(diff, "@@ -{old_range} +{new_range} @@");
    lines(&mut diff, ' ', &want[start..prefix]);
    lines(&mut diff, '-', &want[prefix..old_end]);
    lines(&mut diff, '+', &got[prefix..new_end]);
    lines(&mut diff, ' ', &want[old_end..old_end + trailing]);
    diff
}

fn range(start: usize, count: usize) -> String {
    match count {
        0 => format!("{start},0"),
        1 => (start + 1).to_string(),
        _ => format!("{},{}", start + 1, count),
    }
}

fn lines(diff: &mut String, marker: char, lines: &[&str]) {
    for line in lines {
        diff.push(marker);
        diff.push_str(line);
        if !line.ends_with('\n') {
            diff.push_str("\n\\ No newline at end of file\n");
        }
    }
}

pub fn normalize_stderr(bytes: &[u8], binary: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    let path = binary.as_os_str().as_bytes();
    let name = binary
        .file_name()
        .expect("binary has a filename")
        .as_bytes();
    let mut normalized = Vec::with_capacity(bytes.len());
    'lines: for mut line in bytes.split_inclusive(|&b| b == b'\n') {
        if let Some(rest) = [path, name].into_iter().find_map(|prefix| {
            line.strip_prefix(prefix)
                .filter(|rest| rest.starts_with(b":"))
        }) {
            normalized.extend_from_slice(b"{prog}");
            line = rest;
        }
        // Only rewrite program slots, never arbitrary quoted file operands.
        for (before, after) in [
            ("Try '", " --help'"),
            (": Try '", " --help'"),
            (": missing operand after '", "'"),
            // runcon(1) names itself as invoked on a kernel without SELinux.
            (": ", " may be used only on a SELinux kernel\n"),
        ] {
            if let Some(rest) = line.strip_prefix(before.as_bytes()) {
                for program in [path, name] {
                    if let Some(tail) = rest
                        .strip_prefix(program)
                        .filter(|s| s.starts_with(after.as_bytes()))
                    {
                        normalized.extend_from_slice(before.as_bytes());
                        normalized.extend_from_slice(b"{prog}");
                        normalized.extend_from_slice(tail);
                        continue 'lines;
                    }
                }
            }
        }
        normalized.extend_from_slice(line);
    }
    normalized
}

#[test]
fn diagnostic_names() {
    for path in ["/usr/bin/cmp", "/build/cmp"] {
        let raw = format!("cmp: missing operand after '{path}'\n{path}: Try '{path} --help'\nTry 'cmp --help'\ncmp: 'cmp' is a file\n");
        assert_eq!(
            normalize_stderr(raw.as_bytes(), Path::new(path)),
            b"{prog}: missing operand after '{prog}'\n{prog}: Try '{prog} --help'\nTry '{prog} --help'\n{prog}: 'cmp' is a file\n"
        );
    }
    let raw = b"runcon: /usr/bin/runcon may be used only on a SELinux kernel\nruncon: /x may be used\n";
    assert_eq!(
        normalize_stderr(raw, Path::new("/usr/bin/runcon")),
        b"{prog}: {prog} may be used only on a SELinux kernel\n{prog}: /x may be used\n"
    );
}
