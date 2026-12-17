//! Member ordering and metadata per ar(1). An ordinary member keeps its
//! original file range until the new archive has been published.
use super::format::{self, Attributes, Member, Source, FIXED};
use super::{Error, Options, Result};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn relative(path: &Path, archive: &Path) -> Result<Vec<u8>> {
    let parent = archive.parent().unwrap_or(Path::new(""));
    if parent.as_os_str().is_empty() || path.is_absolute() {
        return Ok(path.as_os_str().as_bytes().to_vec());
    }
    let parent = parent.canonicalize()?;
    let target = path.canonicalize()?;
    let common = parent
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = PathBuf::new();
    for _ in parent.components().skip(common) {
        result.push("..");
    }
    result.extend(target.components().skip(common));
    Ok(result.as_os_str().as_bytes().to_vec())
}

impl Options {
    fn insert_at(&self, members: &[Member]) -> usize {
        if let Some((after, name)) = &self.position {
            if let Some(i) = self.find(members, name.as_bytes()) {
                return i + usize::from(*after);
            }
        }
        members.len()
    }

    fn add(&self, members: &mut Vec<Member>, m: Member, operand: &[u8]) -> Result<()> {
        if self.op == b'r' {
            // Only original members have an offset in this archive. E25 bar
            // also replaces earlier operands, preserving its last input wins rule.
            if let Some(i) = members.iter().position(|old| {
                (old.offset != 0 || self.encoder.is_some())
                    && self.key(&old.name) == self.key(&m.name)
            }) {
                if self.update && m.attrs.date <= members[i].attrs.date {
                    members[i].offset = 0;
                    return Ok(());
                }
                self.action(b'r', operand)?;
                if self.position.is_none() {
                    members[i] = m;
                    return Ok(());
                }
                members.remove(i);
            } else {
                if members.len() >= format::MEMBER_LIMIT {
                    return Err("too many archive members".into());
                }
                self.action(b'a', operand)?;
            }
            members.insert(self.insert_at(members), m);
        } else {
            if members.len() >= format::MEMBER_LIMIT {
                return Err("too many archive members".into());
            }
            self.action(b'a', operand)?;
            members.push(m);
        }
        Ok(())
    }

    fn add_file(&self, members: &mut Vec<Member>, path: &Path) -> Result<()> {
        let raw = path.as_os_str().as_bytes();
        let mut f = File::open(path).map_err(|e| Error::file(path, e))?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Err(Error::at(raw, "not a regular file"));
        }
        let name = if self.thin {
            let mut magic = [0; 8];
            if meta.len() >= 8 {
                f.read_exact(&mut magic)?;
                if magic == *format::THIN {
                    // A thin archive added to another contributes references,
                    // rebased once. Do not recursively open nested archives.
                    let (_, nested) = format::read(&mut f, path)?;
                    for mut item in nested {
                        let Source::File(source) = &item.source else {
                            return Err("expected a thin member".into());
                        };
                        item.name = relative(source, &self.archive)?;
                        item.offset = 0;
                        self.add(members, item, raw)?;
                    }
                    return Ok(());
                }
            }
            relative(path, &self.archive)?
        } else {
            self.key(raw).to_vec()
        };
        let attrs = if self.actual {
            Attributes {
                date: meta.mtime(),
                uid: meta.uid(),
                gid: meta.gid(),
                mode: meta.mode(),
            }
        } else {
            FIXED
        };
        self.add(
            members,
            Member {
                name,
                attrs,
                size: meta.len(),
                source: Source::File(path.into()),
                offset: 0,
            },
            raw,
        )
    }

    pub(super) fn edit(&self, members: &mut Vec<Member>) -> Result<()> {
        if !self.paths && !self.thin {
            for m in members.iter_mut() {
                let name = self.key(&m.name);
                if name.len() != m.name.len() {
                    m.name = name.to_vec();
                }
            }
        }
        for input in &self.inputs {
            let raw = input.as_bytes();
            match self.op {
                b'r' | b'q' => self.add_file(members, Path::new(input))?,
                b'd' | b'm' => {
                    if let Some(i) = self.find(members, raw) {
                        let m = members.remove(i);
                        self.action(self.op, &m.name)?;
                        if self.op == b'm' {
                            members.insert(self.insert_at(members), m);
                        }
                    } else if self.op == b'm' {
                        return Err(Error::at(raw, "no such member"));
                    }
                }
                _ => {}
            }
        }
        if let Some(deps) = &self.deps {
            if self.thin {
                return Err("library dependencies need a regular archive".into());
            }
            // GNU ar(1) l. The deps capture places this NUL-terminated record
            // after the first ordinary member.
            let name = b"__.LIBDEP";
            members.retain(|m| m.name != name);
            let mut data = deps.clone();
            data.push(0);
            members.insert(
                members.len().min(1),
                Member {
                    name: name.to_vec(),
                    attrs: FIXED,
                    size: data.len() as u64,
                    source: Source::Inline(data),
                    offset: 0,
                },
            );
        }
        Ok(())
    }
}
