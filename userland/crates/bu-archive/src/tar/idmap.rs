//! GNU tar 1.35 §4.3.1. A map is keyed by the original ID, before
//! --owner or --group supplies a fallback for unmatched input.
use super::*;
use std::{collections::BTreeMap, fs::File};

#[derive(Default)]
pub(super) struct Map(BTreeMap<u32, (Option<Vec<u8>>, u32)>);

impl Map {
    pub fn read(file: &[u8], table: &str) -> Result<Self> {
        let input = File::open(path(file)).map_err(|e| {
            let _ = io::stderr().write_all(
                &[
                    b"tar: ",
                    file,
                    b": Cannot open: ",
                    bu_diag::file_error(&e).as_bytes(),
                    b"\n",
                ]
                .concat(),
            );
            bad("Error is not recoverable: exiting now")
        })?;
        let mut data = Vec::new();
        input.take(EXT_LIMIT as u64 + 1).read_to_end(&mut data)?;
        if data.len() > EXT_LIMIT {
            return Err(bad("owner or group map too large"));
        }
        let accounts = extract::Accounts::default();
        let resolve = |s: &[u8]| -> Option<u32> {
            if let Some(n) = s.strip_prefix(b"+") {
                return digits(n, 10).ok()?.try_into().ok();
            }
            let id = accounts.resolve(table, s, u32::MAX);
            (id != u32::MAX).then_some(id)
        };
        let mut map = BTreeMap::new();
        let mut failed = false;
        for (i, line) in data.split(|&c| c == b'\n').enumerate() {
            let fields = fields(line);
            if fields.is_empty() {
                continue;
            }
            let parse = || {
                let [from, to] = fields.as_slice() else {
                    return None;
                };
                let id = resolve(from)?;
                let (name, num) = if let Some(at) = to.iter().position(|&b| b == b':') {
                    (
                        Some(to[..at].to_vec()),
                        digits(&to[at + 1..], 10).ok()?.try_into().ok()?,
                    )
                } else {
                    ((!to.starts_with(b"+")).then(|| to.clone()), resolve(to)?)
                };
                Some((id, (name, num)))
            };
            if let Some((k, v)) = parse() {
                map.insert(k, v);
            } else {
                let mut err = io::stderr().lock();
                err.write_all(b"tar: ")?;
                err.write_all(file)?;
                write!(err, ":{}: ", i + 1)?;
                if let [from, to] = fields.as_slice() {
                    let invalid = if resolve(from).is_none() { from } else { to };
                    let kind = if table == "/etc/passwd" { "UID" } else { "GID" };
                    write!(err, "can't obtain {kind} of ")?;
                    err.write_all(invalid)?;
                    writeln!(err)?;
                } else {
                    writeln!(err, "malformed line")?;
                }
                failed = true;
            }
        }
        if failed {
            return Err(bad(
                "errors reading map file\ntar: Error is not recoverable: exiting now",
            ));
        }
        Ok(Self(map))
    }

    pub fn translate(
        &self,
        original: u32,
        id: &mut u32,
        fallback: &Option<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        match self.0.get(&original) {
            Some((name, mapped)) => {
                *id = *mapped;
                name.clone()
            }
            None => fallback.clone(),
        }
    }
}

fn fields(line: &[u8]) -> Vec<Vec<u8>> {
    let mut result = Vec::new();
    let mut word = Vec::new();
    let mut quote = None;
    let mut bytes = line.iter().copied();
    while let Some(b) = bytes.next() {
        if Some(b) == quote {
            quote = None;
        } else if b == b'\\' && quote != Some(b'\'') {
            word.push(bytes.next().unwrap_or(b));
        } else if quote.is_some() {
            word.push(b);
        } else if matches!(b, b'\'' | b'"') {
            quote = Some(b);
        } else if b == b'#' {
            break;
        } else if b.is_ascii_whitespace() {
            if !word.is_empty() {
                result.push(std::mem::take(&mut word));
            }
        } else {
            word.push(b);
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    if quote.is_some() {
        result.truncate(1);
    }
    result
}
