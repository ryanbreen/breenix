//! GNU tar manual, Controlling Extended Header Keywords, and POSIX pax.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub(crate) struct Keywords {
    pub active: bool,
    delete: Vec<Vec<u8>>,
    pub(super) global: Vec<u8>,
    pub(super) local: Vec<u8>,
    name: Option<Vec<u8>>,
    global_name: Option<Vec<u8>>,
    time: Option<i64>,
    global_time: Option<i64>,
}

pub(super) fn time((sec, ns): (i64, i64)) -> String {
    if ns == 0 {
        return sec.to_string();
    }
    let total = i128::from(sec) * 1_000_000_000 + i128::from(ns);
    format!(
        "{}{}.{:09}",
        if total < 0 { "-" } else { "" },
        total.abs() / 1_000_000_000,
        total.abs() % 1_000_000_000
    )
    .trim_end_matches('0')
    .to_owned()
}

fn structural(key: &[u8]) -> bool {
    key.starts_with(b"GNU.sparse.") || matches!(key, b"GNU.dumpdir" | b"GNU.volume.label")
}

impl Keywords {
    pub(super) fn parse(&mut self, arg: &[u8]) -> Result<()> {
        self.active = true;
        // GNU 1.35 emits each set in reverse argument order (pax-keys).
        let mut global = vec![];
        let mut local = vec![];
        for item in arg.split(|&c| c == b',') {
            let eq = item
                .iter()
                .position(|&c| c == b'=')
                .ok_or_else(|| bad("invalid pax keyword"))?;
            let left = item[..eq].trim_ascii();
            let key = left.strip_suffix(b":").unwrap_or(left);
            if key.is_empty() || key.contains(&b'\n') || structural(key) {
                return Err(bad("invalid or reserved pax keyword"));
            }
            let value = &item[eq + 1..];
            let stamp;
            let value =
                if let Some(date) = value.strip_prefix(b"{").and_then(|v| v.strip_suffix(b"}")) {
                    stamp = time(
                        selection::parse_date(date, "pax-option", false)?
                            .ok_or_else(|| bad("invalid pax time"))?,
                    );
                    stamp.as_bytes()
                } else {
                    value
                };
            match key {
                b"delete" => self.delete.push(value.to_vec()),
                b"exthdr.name" => self.name = Some(value.to_vec()),
                b"globexthdr.name" => self.global_name = Some(value.to_vec()),
                b"exthdr.mtime" => self.time = Some(timestamp(value)?.0),
                b"globexthdr.mtime" => self.global_time = Some(timestamp(value)?.0),
                _ => {
                    let list = if left == key { &mut global } else { &mut local };
                    let mut row = vec![];
                    write::raw_record(&mut row, key, value)?;
                    list.push(row);
                }
            }
        }
        for (out, rows) in [(&mut self.global, global), (&mut self.local, local)] {
            if rows.is_empty() {
                continue;
            }
            let mut buf = vec![];
            for row in rows.into_iter().rev() {
                buf.extend(row);
            }
            buf.append(out);
            if buf.len() > EXT_LIMIT {
                return Err(bad("excess tar metadata"));
            }
            *out = buf;
        }
        Ok(())
    }

    pub(super) fn deleted(&self, key: &[u8]) -> bool {
        !structural(key)
            && self
                .delete
                .iter()
                .any(|pat| bu_walk::matches_bytes(pat, key, false))
    }

    pub(super) fn extended(&self, w: &mut impl Write, e: &Entry, mut p: Vec<u8>) -> Result<()> {
        if p.is_empty() {
            return Ok(());
        }
        p.extend_from_slice(&self.local);
        let default = if std::env::var_os("POSIXLY_CORRECT").is_some() {
            &b"%d/PaxHeaders.%p/%f"[..]
        } else {
            b"%d/PaxHeaders/%f"
        };
        let label = expand(self.name.as_deref().unwrap_or(default), &e.name)?;
        write::prefix(w, &label, b'x', &p, self.time.unwrap_or(e.mtime.0))
    }

    pub(crate) fn start(
        &self,
        w: &mut impl Write,
        format: Format,
        label: Option<&[u8]>,
    ) -> Result<()> {
        if label.is_none() && self.global.is_empty() {
            return Ok(());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs() as i64;
        if format == Format::Gnu {
            if let Some(name) = label {
                return write::volume(w, name, now);
            }
            return Ok(());
        }
        let mut p = vec![];
        if let Some(name) = label {
            write::record(&mut p, "GNU.volume.label", name)?;
        }
        p.extend_from_slice(&self.global);
        // The reference appends := values to each header it emits, including
        // a global header, and does not create a header for := alone.
        p.extend_from_slice(&self.local);
        let name = if let Some(pattern) = &self.global_name {
            expand(pattern, b"")?
        } else {
            let base = if std::env::var_os("POSIXLY_CORRECT").is_some() {
                format!("GlobalHead.{}.1", std::process::id())
            } else {
                "GlobalHead.1".to_owned()
            };
            std::env::temp_dir()
                .join(base)
                .as_os_str()
                .as_bytes()
                .to_vec()
        };
        write::prefix(w, &name, b'g', &p, self.global_time.unwrap_or(now))
    }
}

pub(super) fn expand(pattern: &[u8], name: &[u8]) -> Result<Vec<u8>> {
    let mut parts = name
        .strip_suffix(b"/")
        .unwrap_or(name)
        .rsplitn(2, |&c| c == b'/');
    let leaf = parts.next().unwrap_or_default();
    let dir = parts.next().unwrap_or(b".");
    let mut out = vec![];
    let mut bytes = pattern.iter().copied();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
        } else {
            match bytes.next() {
                Some(b'f') => out.extend_from_slice(leaf),
                Some(b'd') => out.extend_from_slice(dir),
                Some(b'p') => write!(out, "{}", std::process::id())?,
                Some(b'n') => out.push(b'1'),
                Some(b'%') => out.push(b'%'),
                _ => return Err(bad("invalid extended header name")),
            }
        }
        if out.len() > PATH_LIMIT {
            return Err(bad("extended header name too long"));
        }
    }
    Ok(out)
}
