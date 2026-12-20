use super::{Algorithm, Diagnostics, Options};
use bu_quote::Style;
use std::{
    ffi::OsStr,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
};

fn quoted(name: &OsStr) -> String {
    String::from_utf8(Style::ShellEscape.quote_bytes(name.as_bytes()))
        .expect("shell escapes nonprinting bytes")
}

fn length(s: &str) -> Option<usize> {
    if !s
        .as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'1'..=b'9'))
    {
        return None;
    }
    s.parse().ok()
}

impl Algorithm {
    fn tagged(label: &str, cksum: bool) -> Option<Self> {
        Some(match label {
            "MD5" => Self::Md5,
            "SHA1" => Self::Sha1,
            "BLAKE2b" => Self::Blake(512),
            _ if label.starts_with("BLAKE2b-") => {
                let n = length(&label[8..])?;
                if !(8..=512).contains(&n) || !n.is_multiple_of(8) {
                    return None;
                }
                Self::Blake(n)
            }
            _ => {
                let (sha3, bits) = if let Some(bits) = label.strip_prefix("SHA3-") {
                    (true, bits)
                } else if cksum && label.starts_with("SHA2-") {
                    (false, &label[5..])
                } else {
                    (false, label.strip_prefix("SHA")?)
                };
                let n = length(bits)?;
                if !matches!(n, 224 | 256 | 384 | 512) {
                    return None;
                }
                if sha3 {
                    Self::Sha3(n)
                } else {
                    Self::Sha2(n)
                }
            }
        })
    }

    fn accepts(self, other: Self) -> bool {
        self == other
            || matches!(
                (self, other),
                (Self::Sha2(0), Self::Sha2(_))
                    | (Self::Sha3(0), Self::Sha3(_))
                    | (Self::Blake(0), Self::Blake(_))
            )
    }

    fn with_size(self, bits: usize) -> Option<Self> {
        match self {
            Self::Md5 if bits == 128 => Some(self),
            Self::Sha1 if bits == 160 => Some(self),
            Self::Sha2(n) if (n == 0 || n == bits) && matches!(bits, 224 | 256 | 384 | 512) => {
                Some(Self::Sha2(bits))
            }
            Self::Sha3(n) if (n == 0 || n == bits) && matches!(bits, 224 | 256 | 384 | 512) => {
                Some(Self::Sha3(bits))
            }
            Self::Blake(n) if (n == 0 || n == bits) && (8..=512).contains(&bits) => {
                Some(Self::Blake(bits))
            }
            _ => None,
        }
    }
}

struct Record {
    algorithm: Algorithm,
    expected: Vec<u8>,
    name: Vec<u8>,
}

fn unescape(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    let mut iter = bytes.iter().copied();
    while let Some(b) = iter.next() {
        result.push(if b == b'\\' {
            match iter.next()? {
                b'n' => b'\n',
                b'r' => b'\r',
                b'\\' => b'\\',
                _ => return None,
            }
        } else {
            b
        });
    }
    Some(result)
}

fn decode(s: &[u8], allow_base64: bool) -> Option<Vec<u8>> {
    if s.is_empty() || s.len() > 128 {
        return None;
    }
    if s.len().is_multiple_of(2) && s.iter().all(u8::is_ascii_hexdigit) {
        s.chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect()
    } else if allow_base64 {
        basenc::decode_base64(s)
    } else {
        None
    }
}

fn parse(
    line: &[u8],
    selected: Option<Algorithm>,
    cksum: bool,
    reversed: &mut Option<bool>,
    current: &mut Algorithm,
) -> Option<Record> {
    let line = line
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t'))
        .map(|i| &line[i..])?;
    let escaped = line.starts_with(b"\\");
    let line = line.strip_prefix(b"\\").unwrap_or(line);
    let end = line.iter().position(|b| matches!(b, b' ' | b'\t' | b'('))?;
    let first = &line[..end];
    let tag = std::str::from_utf8(first)
        .ok()
        .and_then(|label| Algorithm::tagged(label, cksum));
    let (algorithm, hash, name) = if let Some(alg) = tag {
        if selected.is_some_and(|a| !a.accepts(alg)) {
            return None;
        }
        *current = alg;
        let rest = &line[end..];
        let rest = rest.strip_prefix(b" ").unwrap_or(rest).strip_prefix(b"(")?;
        // Names may themselves contain parentheses and equals signs.
        let close = rest.iter().rposition(|&b| b == b')')?;
        let digest = rest[close + 1..]
            .trim_ascii_start()
            .strip_prefix(b"=")?
            .trim_ascii_start();
        (alg, digest, &rest[..close])
    } else {
        if line[end] == b'(' {
            return None;
        }
        let rest = &line[end + 1..];
        let marked = rest.strip_prefix(b"*").or_else(|| rest.strip_prefix(b" "));
        let name = match *reversed {
            Some(true) => rest,
            Some(false) => marked?,
            None => marked.unwrap_or(rest),
        };
        if name.is_empty() {
            return None;
        }
        (selected?, first, name)
    };
    let expected = decode(hash, cksum)?;
    let record = Record {
        algorithm: algorithm.with_size(expected.len() * 8)?,
        expected,
        name: if escaped {
            unescape(name)?
        } else {
            name.to_vec()
        },
    };
    if tag.is_none() {
        reversed.get_or_insert(!matches!(line.get(end + 1), Some(b' ' | b'*')));
    }
    Some(record)
}

#[derive(Default)]
struct Report {
    malformed: usize,
    unreadable: usize,
    mismatch: usize,
    valid: usize,
    verified: usize,
}

impl Options {
    pub(super) fn verify(
        &self,
        diag: &Diagnostics,
        out: &mut impl Write,
        list: &OsStr,
    ) -> io::Result<bool> {
        let label = if list == "-" {
            "'standard input'".into()
        } else {
            quoted(list)
        };
        let input = match bu_io::input(list) {
            Ok(input) => input,
            Err(e) => {
                diag.error(format!("{label}: {}", bu_diag::file_error(&e)), 1);
                return Ok(false);
            }
        };
        let mut reversed = None;
        let mut report = Report::default();
        let mut current = self.algorithm.unwrap_or(Algorithm::Crc);
        for (index, line) in input.split(b'\n').enumerate() {
            let line = match line {
                Ok(l) => l,
                Err(_) => {
                    diag.error(format!("{label}: read error"), 1);
                    return Ok(false);
                }
            };
            let line = line.split(|&b| b == 0).next().unwrap();
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            // A list on stdin already holds the lock that digest("-") would need.
            let Some(record) = parse(
                line,
                self.algorithm,
                diag.0 == "cksum",
                &mut reversed,
                &mut current,
            )
            .filter(|record| list != "-" || record.name != b"-") else {
                report.malformed += 1;
                if self.warn {
                    let alg = current.label();
                    diag.error(
                        format!(
                            "{label}: {}: improperly formatted {alg} checksum line",
                            index + 1
                        ),
                        1,
                    );
                }
                continue;
            };
            report.valid += 1;
            current = record.algorithm;
            let path = OsStr::from_bytes(&record.name);
            if self.debug {
                diag.error(
                    format_args!("{}: portable Rust implementation", record.algorithm.label()),
                    0,
                );
            }
            let status = match record.algorithm.digest(path) {
                Ok((bytes, _)) if bytes == record.expected => {
                    report.verified += 1;
                    if self.quiet {
                        continue;
                    }
                    "OK"
                }
                Ok(_) => {
                    report.mismatch += 1;
                    "FAILED"
                }
                Err(e) if self.ignore_missing && e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    report.unreadable += 1;
                    diag.error(format!("{}: {}", quoted(path), bu_diag::file_error(&e)), 1);
                    "FAILED open or read"
                }
            };
            if self.status {
                continue;
            }
            if diag.0 == "sha256sum" {
                let escape = record
                    .name
                    .iter()
                    .any(|b| matches!(b, b'\\' | b'\n' | b'\r'));
                if escape {
                    out.write_all(b"\\")?;
                }
                super::filename(out, &record.name, escape)?;
            } else {
                write!(out, "{}", quoted(path))?;
            }
            writeln!(out, ": {status}")?;
            out.flush()?;
        }
        if report.valid == 0 {
            diag.error(
                format!("{label}: no properly formatted checksum lines found"),
                1,
            );
            return Ok(false);
        }
        if !self.status {
            for (n, one, many) in [
                (
                    report.malformed,
                    "line is improperly formatted",
                    "lines are improperly formatted",
                ),
                (
                    report.unreadable,
                    "listed file could not be read",
                    "listed files could not be read",
                ),
                (
                    report.mismatch,
                    "computed checksum did NOT match",
                    "computed checksums did NOT match",
                ),
            ] {
                if n > 0 {
                    diag.error(
                        format!("WARNING: {n} {}", if n == 1 { one } else { many }),
                        1,
                    );
                }
            }
            if self.ignore_missing && report.verified == 0 {
                diag.error(format!("{label}: no file was verified"), 1);
            }
        }
        Ok(report.verified > 0
            && report.unreadable == 0
            && report.mismatch == 0
            && (!self.strict || report.malformed == 0))
    }
}
