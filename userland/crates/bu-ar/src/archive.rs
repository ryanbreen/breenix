//! Archive access for object tools. Member names never become output paths.
use super::{format, Error, Member, Source};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::Path;

pub enum Input {
    Archive(Archive),
    Object(File),
}
pub struct Header<'a>(&'a Member);

impl Header<'_> {
    pub fn write(&self, out: &mut dyn Write) -> io::Result<()> {
        super::show::header(self.0, out)?;
        out.write_all(&self.0.name)?;
        writeln!(out)
    }
}

pub struct Archive {
    file: Option<File>,
    thin: bool,
    /// The archive starts with a symbol index.
    indexed: bool,
    members: Vec<Member>,
}

fn invalid(err: Error) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        String::from_utf8(err.0).unwrap_or_else(|_| "invalid archive member".into()),
    )
}

impl Archive {
    // Return the same, rewound descriptor for an ordinary object.
    pub fn detect(mut file: File, path: &Path) -> io::Result<Input> {
        let mut magic = [0; 8];
        let probe = file.read_exact(&mut magic);
        file.rewind()?;
        if let Err(e) = probe {
            if e.kind() != io::ErrorKind::UnexpectedEof {
                return Err(e);
            }
            return Ok(Input::Object(file));
        }
        if &magic != format::MAGIC && &magic != format::THIN {
            return Ok(Input::Object(file));
        }
        let (thin, members) = format::read(&mut file, path).map_err(invalid)?;
        let mut first = [0; 2];
        file.seek(io::SeekFrom::Start(8))?;
        let indexed = file.read_exact(&mut first).is_ok() && &first == b"/ ";
        Ok(Input::Archive(Self {
            file: Some(file),
            thin,
            indexed,
            members,
        }))
    }

    pub fn visit(
        &mut self,
        mut visit: impl FnMut(&[u8], &[u8], Header) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut bytes = Vec::new();
        for m in &self.members {
            bytes.clear();
            m.copy(&mut self.file, &mut bytes).map_err(invalid)?;
            visit(&m.name, &bytes, Header(m))?;
        }
        Ok(())
    }

    // Read the stored GNU map, including its ordering and omissions. Its
    // offsets point to member headers, not the start of the object bytes.
    pub fn print_map(&mut self, archive: Option<&[u8]>, out: &mut dyn Write) -> io::Result<()> {
        let file = self.file.as_mut().unwrap();
        file.seek(io::SeekFrom::Start(8))?;
        if file.metadata()?.len() == 8 {
            return Ok(());
        }
        let mut header = [0; 60];
        file.read_exact(&mut header)?;
        let width = if header.starts_with(b"/ ") {
            4
        } else if header.starts_with(b"/SYM64/ ") {
            8
        } else {
            return Ok(());
        };
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid archive index");
        let size = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(bad)?;
        let data = format::read_table(file, size).map_err(invalid)?;
        let number = |b: &[u8]| b.iter().fold(0u64, |n, &v| (n << 8) | u64::from(v));
        let count = number(data.get(..width).ok_or_else(bad)?) as usize;
        if count == 0 {
            return Ok(());
        }
        let (offsets, mut names) = data[width..]
            .split_at_checked(count.checked_mul(width).ok_or_else(bad)?)
            .ok_or_else(bad)?;
        if let Some(path) = archive {
            write!(out, "Index of archive ")?;
            out.write_all(path)?;
            writeln!(
                out,
                ": ({count} {}, {:#x} bytes in the symbol table)",
                if count == 1 { "entry" } else { "entries" },
                names.len()
            )?;
        } else {
            writeln!(out, "\nArchive index:")?;
        }
        let mut previous = None;
        for entry in offsets.chunks_exact(width) {
            let pos = number(entry).checked_add(60).ok_or_else(bad)?;
            let i = self
                .members
                .binary_search_by_key(&pos, |m| m.offset)
                .map_err(|_| bad())?;
            let n = names.iter().position(|&c| c == 0).ok_or_else(bad)?;
            if let Some(path) = archive {
                if previous != Some(i) {
                    write!(out, "Contents of binary ")?;
                    out.write_all(path)?;
                    write!(out, "(")?;
                    out.write_all(&self.members[i].name)?;
                    writeln!(out, ") at offset {:#x}", number(entry))?;
                    previous = Some(i);
                }
                write!(out, "\t")?;
                out.write_all(&names[..n])?;
            } else {
                out.write_all(&names[..n])?;
                out.write_all(b" in ")?;
                out.write_all(&self.members[i].name)?;
            }
            writeln!(out)?;
            names = &names[n + 1..];
        }
        Ok(())
    }

    /// Pass each member's name and contents through `transform`. A deterministic
    /// archive has no dates, owners, or modes of its own. In any other, a member is
    /// new unless `dates` keeps its old date.
    pub fn rewrite(
        mut self,
        out: &mut File,
        deterministic: bool,
        dates: bool,
        mut transform: impl FnMut(&[u8], &[u8]) -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        if self.thin {
            return Err(io::Error::other("cannot rewrite a thin archive"));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let mut bytes = Vec::new();
        for m in &mut self.members {
            bytes.clear();
            m.copy(&mut self.file, &mut bytes).map_err(invalid)?;
            let data = transform(&m.name, &bytes)?;
            m.size = data.len() as u64;
            m.source = Source::Inline(data);
            if deterministic {
                m.attrs = format::FIXED;
            } else if !dates {
                m.attrs.date = now;
            }
        }
        format::write::<true>(
            out,
            &mut None,
            &self.members,
            false,
            self.indexed,
            !deterministic,
        )
        .map_err(invalid)
    }
}
