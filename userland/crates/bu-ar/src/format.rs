//! Common archive framing from Solaris ar(3HEAD) and FreeBSD ar(5).
//! The GNU thin variant stores only special members in the archive. The
//! thin, default, and symbols captures pin padding and special header bytes.
use super::{elf, Error, Result};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub(super) const MAGIC: &[u8; 8] = b"!<arch>\n";
pub(super) const THIN: &[u8; 8] = b"!<thin>\n";
const HEADER: usize = 60;
pub(super) const SHORT: usize = 15; // ar_name is 16 bytes including '/'.

// Callers check the range against the containing file or member first.
pub(super) fn read_table(file: &mut (impl Read + ?Sized), size: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size)?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) enum Source {
    Archive(u64),
    File(PathBuf),
    Inline(Vec<u8>),
}

#[derive(Clone, Copy)]
pub(crate) struct Attributes {
    pub date: i64,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

pub(super) const FIXED: Attributes = Attributes {
    date: 0,
    uid: 0,
    gid: 0,
    mode: 0o644,
};

pub struct Member {
    pub name: Vec<u8>,
    pub(crate) attrs: Attributes,
    pub(crate) size: u64,
    pub(crate) source: Source,
    pub(crate) offset: u64,
}

impl Member {
    pub fn copy(&self, archive: &mut Option<File>, out: &mut dyn Write) -> Result<()> {
        let mut external;
        let input = match &self.source {
            Source::Archive(offset) => {
                let file = archive.as_mut().ok_or("missing input archive")?;
                file.seek(SeekFrom::Start(*offset))?;
                file
            }
            Source::File(path) => {
                external = File::open(path).map_err(|e| Error::file(path, e))?;
                if !external.metadata()?.is_file() {
                    return Err("expected regular file".into());
                }
                &mut external
            }
            Source::Inline(data) => {
                out.write_all(data)?;
                return Ok(());
            }
        };
        if io::copy(&mut input.take(self.size), out)? != self.size {
            return Err(Error::at(&self.name, "truncated archive member"));
        }
        Ok(())
    }
}

fn number(field: &[u8], base: u32) -> Result<i64> {
    let s = std::str::from_utf8(field)
        .map_err(|_| "invalid numeric field")?
        .trim_end_matches(' ');
    if s.is_empty() {
        return Ok(0);
    }
    i64::from_str_radix(s, base).map_err(|_| "invalid numeric field".into())
}
fn unsigned(field: &[u8]) -> Result<usize> {
    number(field, 10)?
        .try_into()
        .map_err(|_| "negative size or offset".into())
}

pub(super) fn read(file: &mut File, path: &Path) -> Result<(bool, Vec<Member>)> {
    let length = file.metadata()?.len();
    let mut magic = [0; 8];
    file.rewind()?;
    file.read_exact(&mut magic)
        .map_err(|_| "file format not recognized")?;
    let thin = &magic == THIN;
    if !thin && &magic != MAGIC {
        return Err("file format not recognized".into());
    }
    let mut names = Vec::new();
    let mut members = Vec::new();
    let mut pos = magic.len() as u64;
    while pos < length {
        file.seek(SeekFrom::Start(pos))?;
        let mut h = [0; HEADER];
        file.read_exact(&mut h)
            .map_err(|_| "truncated archive header")?;
        if &h[58..] != b"`\n" || h[48] == b' ' {
            return Err("invalid archive header".into());
        }
        let name = &h[..16];
        let field = &name[..name.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1)];
        let mut size = unsigned(&h[48..58])?;
        let special = matches!(field, b"/" | b"/SYM64/" | b"//");
        let stored = if thin && !special { 0 } else { size as u64 };
        let mut data = pos + HEADER as u64;
        pos = data + stored + stored % 2;
        if pos > length {
            return Err("truncated archive member".into());
        }
        if stored % 2 != 0 {
            file.seek(SeekFrom::Start(pos - 1))?;
            let mut pad = [0];
            file.read_exact(&mut pad)?;
            if pad != [b'\n'] {
                return Err("missing archive member padding".into());
            }
            // Both a GNU name table and an inline BSD name are read
            // immediately. The padding probe left the cursor at the end.
            if field == b"//" || field.starts_with(b"#1/") {
                file.seek(SeekFrom::Start(data))?;
            }
        }
        if special {
            if field == b"//" {
                if !names.is_empty() {
                    return Err("invalid long name table".into());
                }
                names = read_table(file, size)?;
            }
            continue;
        }
        let mut extended;
        let name = if let Some(n) = field.strip_prefix(b"#1/") {
            // ar(5) BSD names are part of ar_size, including any trailing NULs.
            let n = unsigned(n)?;
            if thin || n > size {
                return Err("invalid BSD name size".into());
            }
            extended = read_table(file, n)?;
            data += n as u64;
            size -= n;
            while extended.last() == Some(&0) {
                extended.pop();
            }
            &extended[..]
        } else if let Some(n) = field.strip_prefix(b"/") {
            let off = unsigned(n)?;
            if n.is_empty() || off >= names.len() || off != 0 && names[off - 1] != b'\n' {
                return Err("invalid archive name offset".into());
            }
            let rest = &names[off..];
            let end = rest
                .windows(2)
                .position(|p| p == b"/\n")
                .ok_or("unterminated long name")?;
            &rest[..end]
        } else {
            field.strip_suffix(b"/").unwrap_or(field)
        };
        if !field.ends_with(b"/")
            && matches!(
                name,
                b"__.SYMDEF" | b"__.SYMDEF SORTED" | b"__.SYMDEF_64" | b"__.SYMDEF_64 SORTED"
            )
        {
            continue;
        }
        if name.is_empty() || name.contains(&0) {
            return Err("invalid member name".into());
        }
        let mut owned = Vec::new();
        owned.try_reserve_exact(name.len())?;
        owned.extend_from_slice(name);
        let source = if thin {
            let parent = path.parent().unwrap_or(Path::new(""));
            let mut source = PathBuf::new();
            source.try_reserve_exact(parent.as_os_str().len() + 1 + name.len())?;
            source.push(parent);
            source.push(OsStr::from_bytes(name));
            Source::File(source)
        } else {
            Source::Archive(data)
        };
        let attrs = Attributes {
            date: number(&h[16..28], 10)?,
            uid: unsigned(&h[28..34])?
                .try_into()
                .map_err(|_| "invalid uid")?,
            gid: unsigned(&h[34..40])?
                .try_into()
                .map_err(|_| "invalid gid")?,
            mode: number(&h[40..48], 8)?
                .try_into()
                .map_err(|_| "invalid mode")?,
        };
        members.try_reserve(1)?;
        members.push(Member {
            name: owned,
            attrs,
            size: size as u64,
            source,
            offset: data,
        });
    }
    Ok((thin, members))
}

fn header(out: &mut dyn Write, name: &[u8], attrs: Option<Attributes>, size: u64) -> Result<()> {
    let mut h = [b' '; HEADER];
    if name.len() > 16 || size > 9_999_999_999 {
        return Err("archive field overflow".into());
    }
    h[..name.len()].copy_from_slice(name);
    if let Some(Attributes {
        date,
        uid,
        gid,
        mode,
    }) = attrs
    {
        let fields = format!("{date:<12}{uid:<6}{gid:<6}{mode:<8o}");
        if fields.len() != 32 {
            return Err("archive metadata overflow".into());
        }
        h[16..48].copy_from_slice(fields.as_bytes());
    }
    h[48..58].copy_from_slice(format!("{size:<10}").as_bytes());
    h[58..].copy_from_slice(b"`\n");
    out.write_all(&h)?;
    Ok(())
}

/// Write an archive. `STRIPPED` leaves out a symbol index that would name no symbol.
pub(super) fn write<const STRIPPED: bool>(
    out: &mut File,
    archive: &mut Option<File>,
    members: &[Member],
    thin: bool,
    indexed: bool,
    actual: bool,
) -> Result<()> {
    let mut table = Vec::new();
    let mut fields = Vec::new();
    fields.try_reserve_exact(members.len())?;
    let mut index = elf::Index::default();
    for (i, m) in members.iter().enumerate() {
        if indexed {
            index.add(archive, m, i)?;
        }
        let name = &m.name;
        if name.is_empty() || name.windows(2).any(|p| p == b"/\n") {
            return Err("invalid member name".into());
        }
        if thin || name.len() > SHORT || name.starts_with(b"/") || name.starts_with(b"#1/") {
            // Include the terminator and possible final alignment byte.
            table.try_reserve(name.len() + 3)?;
            fields.push(format!("/{}", table.len()).into_bytes());
            table.extend(name);
            table.extend(b"/\n");
        } else {
            let mut field = name.clone();
            field.push(b'/');
            fields.push(field);
        }
    }
    if table.len() % 2 != 0 {
        table.push(b'\n');
    }
    out.write_all(if thin { THIN } else { MAGIC })?;
    if index.present && !(STRIPPED && index.is_empty()) {
        let size = index.size();
        let mut pos = MAGIC.len() + HEADER + size;
        if !table.is_empty() {
            pos += HEADER + table.len();
        }
        let mut offsets = Vec::new();
        offsets.try_reserve_exact(members.len())?;
        for m in members {
            offsets.push(u32::try_from(pos).map_err(|_| "archive exceeds 32-bit index limit")?);
            pos += HEADER;
            if !thin {
                pos += (m.size + m.size % 2) as usize;
            }
        }
        let mut attr = Attributes { mode: 0, ..FIXED };
        if actual {
            use std::os::unix::fs::MetadataExt;
            let meta = out.metadata()?;
            attr.date = meta.mtime();
            attr.uid = meta.uid();
            attr.gid = meta.gid();
        }
        header(out, b"/", Some(attr), size as u64)?;
        index.write(out, &offsets)?;
    }
    if !table.is_empty() {
        header(out, b"//", None, table.len() as u64)?;
        out.write_all(&table)?;
    }
    for (field, m) in fields.iter().zip(members) {
        header(out, field, Some(m.attrs), m.size)?;
        if !thin {
            m.copy(archive, out)?;
            if m.size % 2 != 0 {
                out.write_all(b"\n")?;
            }
        }
    }
    Ok(())
}
