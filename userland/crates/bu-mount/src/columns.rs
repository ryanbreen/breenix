//! Bounded, byte-preserving tables for findmnt and lsblk.
use std::io::{self, Write};
pub type Row = Vec<Vec<u8>>;

/// A column name no table offers, kept as the bytes the caller gave.
#[derive(Debug)]
pub struct UnknownColumn(pub Vec<u8>);
impl std::fmt::Display for UnknownColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown column: ")?;
        for &b in &self.0 {
            if b.is_ascii_graphic() || b == b' ' {
                write!(f, "{}", char::from(b))?;
            } else {
                write!(f, "\\x{b:02x}")?;
            }
        }
        Ok(())
    }
}
impl std::error::Error for UnknownColumn {}

/// The diagnostic line for an unknown column, with the name's bytes as given.
pub fn unknown_column(program: &str, error: &io::Error) -> Option<Vec<u8>> {
    let UnknownColumn(name) = error.get_ref()?.downcast_ref()?;
    Some([program.as_bytes(), b": unknown column: ", name, b"\n"].concat())
}

pub fn names(list: &[u8], default: &str, valid: &str) -> io::Result<Vec<String>> {
    let mut cols = Vec::new();
    let mut add = |s: &[u8]| {
        for c in s.split(|&b| b == b',') {
            let key = valid
                .split_ascii_whitespace()
                .find(|k| k.as_bytes().eq_ignore_ascii_case(c))
                .ok_or_else(|| io::Error::other(UnknownColumn(c.to_vec())))?;
            if cols.len() >= 32 {
                return Err(io::Error::other("too many columns"));
            }
            cols.push(key.to_owned());
        }
        Ok(())
    };
    if let Some(extra) = list.strip_prefix(b"+") {
        add(default.as_bytes())?;
        add(extra)?
    } else {
        add(list)?
    }
    Ok(cols)
}
fn width(s: &[u8]) -> usize {
    std::str::from_utf8(s).map_or(s.len(), |u| u.chars().count())
}
#[derive(Default)]
pub struct Table {
    rows: Vec<Row>,
    bytes: usize,
}
impl Table {
    pub fn push(&mut self, row: Row) -> io::Result<()> {
        self.bytes += row.iter().map(|v| v.len() + 24).sum::<usize>();
        if self.bytes > 8 * 1024 * 1024 {
            return Err(io::Error::other("oversized output table"));
        }
        self.rows.push(row);
        Ok(())
    }
    pub fn print(
        &self,
        out: &mut impl Write,
        cols: &[String],
        headers: bool,
        raw: bool,
    ) -> io::Result<()> {
        let mut widths: Vec<usize> = cols
            .iter()
            .map(|c| if !raw && c == "SIZE" { 5 } else { 0 })
            .collect();
        let title: Row = cols.iter().map(|s| s.as_bytes().to_vec()).collect();
        let rows = headers.then_some(&title).into_iter().chain(&self.rows);
        if !raw {
            for row in rows.clone() {
                for (w, v) in widths.iter_mut().zip(row) {
                    *w = (*w).max(width(v));
                }
            }
        }
        for (line, row) in rows.enumerate() {
            for (i, v) in row.iter().enumerate() {
                if i > 0 {
                    out.write_all(b" ")?;
                }
                let right = matches!(
                    cols[i].as_str(),
                    "ID" | "PARENT" | "SIZE" | "RO" | "RM" | "FSAVAIL" | "FSUSE%"
                );
                let pad = widths[i].saturating_sub(width(v));
                if right {
                    write!(out, "{:pad$}", "")?;
                }
                if raw && !(headers && line == 0) {
                    for b in v {
                        if b.is_ascii_whitespace() || *b == b'\\' || b.is_ascii_control() {
                            write!(out, "\\x{b:02x}")?
                        } else {
                            out.write_all(&[*b])?;
                        }
                    }
                } else {
                    out.write_all(v)?;
                }
                if !right && i + 1 < row.len() {
                    write!(out, "{:pad$}", "")?;
                }
            }
            writeln!(out)?;
        }
        Ok(())
    }
}

/// Traverse a forest without recursion. Bound indentation even for cyclic input.
pub fn order(parents: &[Option<usize>], ascii: bool) -> io::Result<Vec<(usize, String)>> {
    let mut children = vec![Vec::new(); parents.len() + 1];
    for (i, parent) in parents.iter().enumerate() {
        children[parent.filter(|&p| p != i).unwrap_or(parents.len())].push(i);
    }
    let mut result = Vec::new();
    let mut stack: Vec<_> = children[parents.len()]
        .iter()
        .rev()
        .map(|&i| (i, None, true))
        .collect();
    let mut prefixes = vec![String::new(); parents.len()];
    while let Some((i, parent, last)) = stack.pop() {
        let mut label = String::new();
        if let Some(p) = parent {
            let prefix: &String = &prefixes[p];
            if prefix.len() > 384 {
                return Err(io::Error::other("tree too deep"));
            }
            let (end, branch, bar) = if ascii {
                ("`-", "|-", "| ")
            } else {
                ("└─", "├─", "│ ")
            };
            label = prefix.clone() + if last { end } else { branch };
            prefixes[i] = prefix.clone() + if last { "  " } else { bar };
        }
        result.push((i, label));
        let list = &children[i];
        for (j, &child) in list.iter().enumerate().rev() {
            stack.push((child, Some(i), j + 1 == list.len()));
        }
    }
    if result.len() != parents.len() {
        return Err(io::Error::other("cyclic device or mount tree"));
    }
    Ok(result)
}
