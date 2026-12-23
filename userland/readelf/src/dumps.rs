//! The contents of the sections that -j, -x, -R, -p, --ctf, and --sframe name.
use super::*;
use std::borrow::Cow;

const DUMPS: [&str; 6] = [
    "display-section",
    "hex-dump",
    "relocated-dump",
    "string-dump",
    "ctf",
    "sframe",
];

/// A section number in the forms that strtoul reads, and nothing after it.
fn number(name: &[u8]) -> Option<usize> {
    let valid = match name {
        [b'0', b'x' | b'X', digits @ ..] => {
            !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit)
        }
        [b'0', digits @ ..] => digits.iter().all(|b| (b'0'..=b'7').contains(b)),
        _ => !name.is_empty() && name.iter().all(u8::is_ascii_digit),
    };
    valid.then(|| debug::number(name) as usize)
}

/// Whether every section was found, and had a form to show it in.
pub(super) fn sections(v: &View, w: &mut dyn Write) -> Result<bool> {
    let e = v.e;
    let mut done = true;
    let mut wanted = vec![0u8; e.sections.len()];
    for option in &v.a.0.options {
        let Some(bit) = DUMPS.iter().position(|name| *name == option.name) else {
            continue;
        };
        let name = option.value.map_or(b".sframe".as_slice(), |v| v.as_bytes());
        let mut found = false;
        let index = number(name);
        for (i, section) in e.sections.iter().enumerate() {
            if index.map_or(section.name == name, |index| index == i) {
                found = true;
                wanted[i] |= 1 << bit;
            }
        }
        if !found {
            // The reference exits with failure only for a number.
            done &= index.is_none();
            let text = match index {
                Some(index) => {
                    format!("Section {index} was not dumped because it does not exist!")
                }
                None => format!(
                    "Section '{}' was not dumped because it does not exist",
                    name.escape_ascii()
                ),
            };
            debug::warn("readelf", w, text)?;
        }
    }
    for (i, wanted) in wanted.into_iter().enumerate() {
        let has = |bit: u8| wanted & 1 << bit != 0;
        if has(0) {
            done &= display(v, i, w)?
        }
        if has(1) {
            hex(v, i, false, w)?
        }
        if has(2) {
            hex(v, i, true, w)?
        }
        if has(3) {
            strings(v, i, w)?
        }
        if has(4) {
            done &= ctf(v, i, w)?
        }
        if has(5) {
            if let Err(text) = debug::sframe(e, i, Tool::Readelf, w)? {
                debug::warn("readelf", w, text)?
            }
        }
    }
    Ok(done)
}

/// Show a section in the form that suits its type.
fn display(v: &View, index: usize, w: &mut dyn Write) -> Result<bool> {
    let s = &v.e.sections[index];
    let skip = |w: &mut dyn Write, why: &str| {
        w.flush()?;
        eprintln!("readelf: Info: Unable to display section {index} - it has {why}");
        Ok(())
    };
    match s.kind {
        0 => skip(w, "a NULL type"),
        8 => skip(w, "no contents"),
        1 => hex(v, index, false, w),
        2 | 11 => symbols::table(v, index, w),
        3 => strings(v, index, w),
        4 | 9 | 19 => relocs::table(v, index, w),
        7 => notes::section(v, s, w),
        kind => {
            let text = format!("Unable to determine how to dump section {index} (type {kind:#x})");
            debug::warn("readelf", w, text)?;
            return Ok(false);
        }
    }?;
    Ok(true)
}

/// The bytes to dump, after the title and the notes that go before them.
fn open<'a>(
    v: &View<'a, '_>,
    index: usize,
    title: &str,
    relocate: bool,
    w: &mut dyn Write,
) -> Result<Option<Cow<'a, [u8]>>> {
    let s = &v.e.sections[index];
    if s.size == 0 || s.kind == 8 {
        write!(w, "Section '")?;
        w.write_all(s.name)?;
        writeln!(w, "' has no data to dump.")?;
        return Ok(None);
    }
    write!(w, "\n{title} dump of section '")?;
    w.write_all(s.name)?;
    match &v.linked {
        Some(name) => writeln!(w, "' in linked file {name}:")?,
        None => writeln!(w, "':")?,
    }
    let packed = s.compressed() && !v.a.has("decompress");
    if packed {
        writeln!(w, " NOTE: This section is compressed, but its contents have NOT been expanded for this dump.")?
    }
    if relocate && !packed {
        for kind in v.e.unsupported(index) {
            let name = s.name.escape_ascii();
            debug::warn(
                "readelf",
                w,
                format!("unable to apply unsupported reloc type {kind} to section {name}"),
            )?
        }
        return Ok(Some(v.e.relocated(index, |_| 0).map_err(bad)?));
    }
    if v.e
        .sections
        .iter()
        .any(|r| matches!(r.kind, 4 | 9) && r.info as usize == index)
        && v.e.kind == 1
    {
        writeln!(w," NOTE: This section has relocations against it, but these have NOT been applied to this dump.")?
    }
    Ok(Some(if packed {
        Cow::Borrowed(s.data)
    } else {
        v.e.contents(index).map_err(bad)?
    }))
}

fn hex(v: &View, index: usize, relocate: bool, w: &mut dyn Write) -> Result {
    let Some(data) = open(v, index, "Hex", relocate, w)? else {
        return Ok(());
    };
    dump(w, &data, v.e.sections[index].addr, true)?;
    writeln!(w)
}

fn strings(v: &View, index: usize, w: &mut dyn Write) -> Result {
    let Some(data) = open(v, index, "String", false, w)? else {
        return Ok(());
    };
    if texts(v.names, &data, w)? {
        writeln!(w)
    } else {
        writeln!(w, "  No strings found in this section.")
    }
}

/// Write each run of text with its offset. A line that goes on after a newline has none.
fn texts(names: &Names, data: &[u8], w: &mut dyn Write) -> Result<bool> {
    let (mut pos, mut more, mut found) = (0, false, false);
    loop {
        let skip = data[pos..].iter().position(|b| (32..127).contains(b));
        let Some(skip) = skip else {
            return Ok(found);
        };
        pos += skip;
        found = true;
        if more {
            write!(w, "{:12}", "")?
        } else {
            write!(w, "  [{pos:6x}]  ")?
        }
        let end = data[pos..].iter().position(|b| matches!(b, 0 | b'\n'));
        let end = end.map_or(data.len(), |n| pos + n);
        w.write_all(&names.encode(&data[pos..end]))?;
        let line = data.get(end) == Some(&b'\n');
        more = line && data.get(end + 1).is_some_and(|b| *b != 0);
        writeln!(w, "{}", if line { "\\n" } else { "" })?;
        pos = (end + 1).min(data.len());
    }
}

fn ctf(v: &View, index: usize, w: &mut dyn Write) -> Result<bool> {
    let find = |option: &str, default: &str, what: &str| {
        let name = v.a.get(option).unwrap_or(default.as_bytes());
        let found = match number(name) {
            Some(index) => (index < v.e.sections.len()).then_some(index),
            None => v.e.sections.iter().position(|s| s.name == name),
        };
        if found.is_none() {
            eprintln!(
                "readelf: Error: No {what} section named {}",
                name.escape_ascii()
            );
        }
        found
    };
    w.flush()?;
    let Some(symbols) = find("ctf-symbols", ".dynsym", "symbol") else {
        return Ok(false);
    };
    let Some(strings) = find("ctf-strings", ".dynstr", "string table") else {
        return Ok(false);
    };
    let result = debug::ctf(
        v.a,
        v.e,
        index,
        Some(symbols),
        Some(strings),
        Tool::Readelf,
        w,
    )?;
    if let Err(text) = result {
        w.flush()?;
        eprintln!("readelf: Error: {text}");
    }
    Ok(true)
}
