//! GNU tar 1.35 §4.2.6, Comparing Archive Members with the File System.
//! A difference returns 1. A damaged archive or missing operand returns 2.
use super::*;
use extract::Accounts;
use std::io::IsTerminal;
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
};

#[derive(Default)]
struct Comparison {
    users: Accounts,
    groups: Accounts,
    differs: bool,
}

impl Comparison {
    fn difference(&mut self, name: &[u8], reason: &str) -> Result<()> {
        self.differs = true;
        let mut out = io::stdout().lock();
        out.write_all(&bu_quote::shown(name, out.is_terminal()))?;
        writeln!(out, ": {reason}")
    }

    fn member(&mut self, o: &Options, base: &Path, e: &Entry, body: &mut impl Read) -> Result<()> {
        let name = &e.name;
        if o.verbose {
            let mut out = o.messages();
            if o.verify {
                out.write_all(b"Verify ")?;
            }
            out.write_all(&o.quoted(name))?;
            out.write_all(b"\n")?;
        }
        let local = |s: &[u8], kind| -> Result<_> {
            let name = extract::clean(&o.rewrite(s.to_vec(), kind)?, o.strip, o.absolute)?;
            Ok(base.join(path(&name)))
        };
        let p = local(name, 0)?;
        let m = match o.source_metadata(&p) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.differs = true;
                let action = if e.kind() == SYM { "readlink" } else { "stat" };
                let mut err = io::stderr().lock();
                err.write_all(b"tar: ")?;
                err.write_all(&reporting::named(name))?;
                return writeln!(err, ": Warning: Cannot {action}: No such file or directory");
            }
            Err(err) => return Err(err),
        };
        if e.hard {
            let target = o.source_metadata(&local(&e.link, 2)?);
            if !target.is_ok_and(|t| (t.dev(), t.ino()) == (m.dev(), m.ino())) {
                self.differs = true;
                let mut out = io::stdout().lock();
                let line = [name.as_slice(), b": Not linked to ", &e.link].concat();
                out.write_all(&bu_quote::shown(&line, out.is_terminal()))?;
                out.write_all(b"\n")?;
            }
            return Ok(());
        }
        // Only difference lines omit the directory marker.
        let name = if e.kind() == DIR && name.len() > 1 {
            name.strip_suffix(b"/").unwrap_or(name)
        } else {
            name
        };
        if m.mode() & TYPE != e.kind() {
            return self.difference(name, "File type differs");
        }
        if e.kind() == SYM {
            if fs::read_link(p)?.as_os_str().as_bytes() != o.rewrite(e.link.clone(), 1)? {
                self.difference(name, "Symlink differs")?;
            }
            return Ok(());
        }
        if m.mode() & 0o7777 != e.mode & 0o7777 {
            self.difference(name, "Mode differs")?;
        }
        if e.kind() == DIR {
            return Ok(());
        }
        if matches!(e.kind(), CHAR | BLOCK) && m.rdev() != e.rdev {
            self.difference(name, "Device number differs")?;
        }
        if e.kind() != FILE {
            return Ok(());
        }
        let (uid, gid) = if o.numeric {
            (e.uid, e.gid)
        } else {
            (
                self.users.resolve("/etc/passwd", &e.user, e.uid),
                self.groups.resolve("/etc/group", &e.group, e.gid),
            )
        };
        if m.uid() != uid {
            self.difference(name, "Uid differs")?;
        }
        if m.gid() != gid {
            self.difference(name, "Gid differs")?;
        }
        if m.mtime() != e.mtime.0 || (e.precise_time && m.mtime_nsec() != e.mtime.1) {
            self.difference(name, "Mod time differs")?;
        }
        if m.len() != e.size {
            self.difference(name, "Size differs")?;
        } else if !equal(&mut File::open(p)?, body, e)? {
            self.difference(name, "Contents differ")?;
        }
        Ok(())
    }
}

// Compare the logical file, including implicit zeroes. A mismatch can
// stop immediately because the caller drains the bounded member reader.
fn equal(file: &mut File, body: &mut impl Read, e: &Entry) -> Result<bool> {
    // Local scratch budget of sixteen POSIX tar blocks per stream.
    let mut disk = [0; 16 * 512];
    let mut archived = [0; 16 * 512];
    let mut compare = |mut n: u64, hole: bool| -> Result<bool> {
        while n > 0 {
            let chunk = n.min(disk.len() as u64) as usize;
            file.read_exact(&mut disk[..chunk])?;
            if hole {
                if disk[..chunk].iter().any(|&b| b != 0) {
                    return Ok(false);
                }
            } else {
                body.read_exact(&mut archived[..chunk])?;
                if disk[..chunk] != archived[..chunk] {
                    return Ok(false);
                }
            }
            n -= chunk as u64;
        }
        Ok(true)
    };
    let Some(map) = &e.spans else {
        return compare(e.size, false);
    };
    let mut pos = 0;
    for &(offset, length) in map {
        if !compare(offset - pos, true)? || !compare(length, false)? {
            return Ok(false);
        }
        pos = offset + length;
    }
    compare(e.size - pos, true)
}

// GNU tar §9.8. Rewind the same descriptor after flushing because a
// checkpoint command could have replaced the archive path.
pub(crate) fn verify(o: &Options, file: &mut File) -> Result<ExitCode> {
    use std::io::Seek;
    file.sync_all()?;
    file.rewind()?;
    // Verification continues the checkpoint sequence, but its reads
    // must not contribute to the final write total, even on error.
    let written = o.progress.bytes.get();
    let result = read_archive(o, file, None, &mut None);
    o.progress.bytes.set(written);
    result
}

pub(crate) fn run(o: &Options, r: &mut Input<impl Read>) -> Result<ExitCode> {
    let mut comparison = Comparison::default();
    let mut selection = Selection::new(o);
    let mut global = Pax::default();
    let mut failure = None;
    while !selection.complete() {
        let Some(e) = next(r, &mut global, &mut failure, o)? else {
            break;
        };
        e.validate()?;
        let mut body = r.take(e.stored);
        if o.verify {
            // Verify earlier archive members too, including those not among
            // the operands of the current append or update.
            let dir = o
                .files
                .iter()
                .find(|f| {
                    e.name == f.name()
                        || e.name
                            .strip_prefix(f.name())
                            .is_some_and(|rest| rest.starts_with(b"/"))
                })
                .map_or(o.dir.as_path(), |f| f.base.as_path());
            comparison.member(o, dir, &e, &mut body)?;
        } else if let Some(dir) = selection.select(&e)? {
            comparison.member(o, dir, &e, &mut body)?;
        }
        let left = body.limit();
        skip(r, left + pad(e.stored, 512))?;
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if !o.verify {
        selection.finish()?;
    }
    Ok(ExitCode::from(u8::from(comparison.differs)))
}
