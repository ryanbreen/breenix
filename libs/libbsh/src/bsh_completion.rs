//! Completion works on the bytes before the cursor. Keep the ambiguous set
//! for the next Tab to avoid scanning the directory again.
use crate::bsh_words;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub fn common_prefix<'a>(first: &'a [u8], last: &[u8]) -> &'a [u8] {
    let len = bu_locale::units(first)
        .zip(bu_locale::units(last))
        .take_while(|((_, a), (_, b))| a == b)
        .map(|((_, bytes), _)| bytes.len())
        .sum::<usize>();
    &first[..len]
}

fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    for &b in bytes {
        if b == b'\n' {
            result.extend(b"'\n'");
            continue;
        }
        if b.is_ascii_whitespace() || b"\\\"'$&;|<>()[]{}*?!#~\x60".contains(&b) {
            result.push(b'\\');
        }
        result.push(b);
    }
    result
}

fn quoted_suffix(bytes: &[u8], quote: u8, js: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in bytes {
        if js {
            match b {
                b'\n' => out.extend(b"\\n"),
                b'\r' => out.extend(b"\\r"),
                _ if b == quote || b == b'\\' => out.extend([b'\\', b]),
                _ => out.push(b),
            }
        } else if quote == b'\'' && b == quote {
            out.extend(b"'\\''");
        } else {
            if quote == b'"' && matches!(b, b'"' | b'\\' | b'$' | b'\x60') {
                out.push(b'\\');
            }
            out.push(b);
        }
    }
    out
}

pub fn executable(path: &Path) -> bool {
    path.is_file()
        && bu_sys::check_access(path.as_os_str().as_bytes(), bu_sys::Access::EXECUTE).is_ok()
}

fn commands(path: &OsStr, globals: &[String], prefix: &[u8]) -> Vec<Vec<u8>> {
    // The caller passes the JavaScript globals, which include the native functions, and the aliases.
    let mut names: Vec<_> = globals
        .iter()
        .map(String::as_str)
        .chain(["source", "help", "logout"])
        .filter(|name| name.as_bytes().starts_with(prefix))
        .map(|name| name.as_bytes().to_vec())
        .collect();
    for dir in std::env::split_paths(path) {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &dir
        };
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.as_bytes().starts_with(prefix) && executable(&entry.path()) {
                names.push(name.as_bytes().to_vec());
            }
        }
    }
    names
}

fn directory(path: &[u8]) -> Vec<u8> {
    let mut result = path.to_vec();
    if !path.ends_with(b"/") {
        result.push(b'/');
    }
    result
}

/// Expand the home directory before looking up the next component. bsh
/// passes literal arguments, so insert the expanded path into the line too.
fn home(user: &[u8]) -> Option<Vec<u8>> {
    if user.is_empty() {
        let value = std::env::var_os("HOME")?;
        return (!value.is_empty()).then(|| directory(value.as_bytes()));
    }
    let passwd = fs::read("/etc/passwd").ok()?;
    passwd.split(|&b| b == b'\n').find_map(|row| {
        let mut fields = row.split(|&b| b == b':');
        if fields.next()? != user {
            return None;
        }
        let path = fields.nth(4)?;
        path.starts_with(b"/").then(|| directory(path))
    })
}

fn files(dir: &[u8], prefix: &[u8]) -> Vec<Vec<u8>> {
    let path = if dir.is_empty() {
        OsStr::new(".")
    } else {
        OsStr::from_bytes(dir)
    };
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let bytes = name.as_bytes();
            if !bytes.starts_with(prefix) || (prefix.is_empty() && bytes.starts_with(b".")) {
                return None;
            }
            Some(if entry.path().is_dir() {
                directory(bytes)
            } else {
                bytes.to_vec()
            })
        })
        .collect()
}

pub fn complete<I: IntoIterator<Item = std::ffi::OsString>>(
    line: &mut Vec<u8>,
    cursor: &mut usize,
    globals: &[String],
    path: &OsStr,
    environment_names: impl FnOnce() -> I,
) -> Vec<Vec<u8>> {
    let mut command = true;
    let Ok(word) = bsh_words::scan(&line[..*cursor], |_| command = false) else {
        return vec![];
    };
    let mut bytes = word.bytes;
    let mut start = word.start;
    let mut js = false;
    let mut quote = word.quote;
    if let Some((at, decoded)) = word.opening {
        js = matches!(line[..at].trim_ascii_end().last(), Some(b'(' | b',' | b'='));
        if js {
            start = at;
            bytes.drain(..decoded);
            command = false;
        }
        if at == start {
            quote = Some(line[at]);
        }
    }
    let raw = &line[start..*cursor];
    let variable = raw.starts_with(b"$") || raw.starts_with(b"\"$");
    let mut base = &[][..];
    let mut choices = if variable {
        environment_names()
            .into_iter()
            .filter(|name| name.as_bytes().starts_with(&bytes[1..]))
            .map(|name| [b"$", name.as_bytes()].concat())
            .collect()
    } else if command && !bytes.contains(&b'/') && !raw.starts_with(b"~") {
        commands(path, globals, &bytes)
    } else {
        if raw.starts_with(b"~") {
            let mut parts = bytes[1..].splitn(2, |&b| b == b'/');
            let Some(mut expanded) = home(parts.next().unwrap()) else {
                return vec![];
            };
            if let Some(rest) = parts.next() {
                expanded.extend(rest);
                bytes = expanded;
            } else {
                replace(line, cursor, word.start, escape(&expanded));
                return vec![expanded];
            }
        }
        let split = bytes.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
        base = &bytes[..split];
        files(base, &bytes[split..])
    };
    choices.sort_unstable();
    choices.dedup();
    if let [first, ..] = choices.as_slice() {
        let shared = common_prefix(first, choices.last().unwrap());
        // A byte already typed may be the start of several distinct scalars.
        let prefix = &first[..shared.len().max(bytes.len() - base.len())];
        // Keep the caller's syntax intact. Insert only the new bytes, inside
        // the delimiters even if the cursor is just past a closing quote.
        if let Some(q) = quote.filter(|_| !raw.starts_with(b"~")) {
            let closed = word.quote.is_none();
            let pos = *cursor - usize::from(closed);
            let mut suffix = quoted_suffix(&prefix[bytes.len() - base.len()..], q, js);
            if !closed && *cursor == line.len() && choices.len() == 1 && !prefix.ends_with(b"/") {
                suffix.push(q);
            }
            *cursor += suffix.len();
            line.splice(pos..pos, suffix);
            return choices;
        }
        let mut replacement = if variable {
            [b"$".as_slice(), &escape(&prefix[1..])].concat()
        } else {
            escape(&[base, prefix].concat())
        };
        if choices.len() == 1 && !prefix.ends_with(b"/") && *cursor == line.len() {
            replacement.push(b' ');
        }
        replace(line, cursor, word.start, replacement);
    }
    choices
}

fn replace(line: &mut Vec<u8>, cursor: &mut usize, start: usize, replacement: Vec<u8>) {
    let end = start + replacement.len();
    line.splice(start..*cursor, replacement);
    *cursor = end;
}

pub fn needs_confirmation(items: &[Vec<u8>]) -> bool {
    items.len() > 100
}

/// Keep terminal control sequences out of both the redraw and the listing.
/// The editing buffer and argv retain the original bytes.
pub fn display(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !bytes.iter().any(u8::is_ascii_control) {
        return bytes.into();
    }
    let mut result = Vec::new();
    for &byte in bytes {
        if byte.is_ascii_control() {
            result.extend([b'^', byte ^ 0x40]);
        } else {
            result.push(byte);
        }
    }
    result.into()
}

pub fn width(bytes: &[u8]) -> usize {
    bu_locale::units(bytes)
        .map(|(ch, _)| bu_locale::wcwidth(ch).max(0) as usize)
        .sum()
}

pub fn columns(items: &[Vec<u8>], cols: usize) -> Vec<u8> {
    let items: Vec<_> = items.iter().map(|name| display(name)).collect();
    let stride = items.iter().map(|item| width(item)).max().unwrap_or(0) + 2;
    let per_row = ((cols + 2) / stride).max(1);
    let mut output = Vec::new();
    for row in items.chunks(per_row) {
        for (i, item) in row.iter().enumerate() {
            if i != 0 {
                output.resize(output.len() + stride - width(&row[i - 1]), b' ');
            }
            output.extend_from_slice(item);
        }
        output.extend(b"\r\n");
    }
    output
}
