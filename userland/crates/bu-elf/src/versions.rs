//! LSB Core, Symbol Versioning. The versym array parallels dynsym.
//! Definition and requirement chains use offsets relative to each record.
use super::{half, string, word, Elf, Result, Section, BAD};
use std::collections::HashMap;

pub const VERDEF: u32 = 0x6fff_fffd;
pub const VERNEED: u32 = 0x6fff_fffe;
pub const VERSYM: u32 = 0x6fff_ffff;

pub struct Definition<'a> {
    pub offset: usize,
    pub revision: u16,
    pub flags: u16,
    pub index: u16,
    pub hash: u32,
    pub name: &'a [u8],
    pub parents: Vec<(usize, &'a [u8])>,
}
pub struct Need<'a> {
    pub offset: usize,
    pub revision: u16,
    pub file: &'a [u8],
    pub requirements: Vec<Requirement<'a>>,
}
pub struct Requirement<'a> {
    pub offset: usize,
    pub hash: u32,
    pub flags: u16,
    pub index: u16,
    pub name: &'a [u8],
}

#[derive(Clone, Copy)]
pub struct Version<'a> {
    pub name: &'a [u8],
    pub index: u16,
    pub imported: bool,
    pub hidden: bool,
}
impl Version<'_> {
    pub fn suffix(&self, name: &mut Vec<u8>, show_index: bool) {
        name.push(b'@');
        if !self.imported && !self.hidden {
            name.push(b'@')
        }
        name.extend(self.name);
        if show_index && self.imported {
            name.extend(format!(" ({})", self.index).bytes())
        }
    }
}

#[derive(Default)]
pub struct Versions<'a> {
    pub definitions: Vec<Definition<'a>>,
    pub needs: Vec<Need<'a>>,
    indices: HashMap<u16, (&'a [u8], bool)>,
    symbols: Option<(usize, &'a [u8])>,
}

impl<'a> Versions<'a> {
    pub fn lookup(&self, raw: u16) -> Option<Version<'a>> {
        let index = raw & 0x7fff;
        if index < 2 {
            return None;
        }
        let &(name, imported) = self.indices.get(&index)?;
        Some(Version {
            name,
            index,
            imported,
            hidden: raw & 0x8000 != 0,
        })
    }
    pub fn symbol(&self, table: &Section, i: usize) -> Option<Version<'a>> {
        self.lookup(self.symbol_index(table, i)?)
    }
    pub fn symbol_index(&self, table: &Section, i: usize) -> Option<u16> {
        let (offset, data) = self.symbols?;
        if table.kind != 11 || offset != table.offset as usize {
            return None;
        }
        let row = data.chunks_exact(2).nth(i)?;
        Some(half(row, 0))
    }
}

// Validate the minimum size, strictly forward links, and containing
// record before following a relative offset, including the last entry.
fn records(
    data: &[u8],
    count: u32,
    width: usize,
    mut visit: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut pos = 0;
    for i in 0..count {
        let rest = data.get(pos..).ok_or(BAD)?;
        if rest.len() < width {
            return Err(BAD);
        }
        let next = word(rest, width - 4) as usize;
        if (next == 0) != (i + 1 == count) || (next != 0 && next < width) {
            return Err(BAD);
        }
        let end = if next == 0 { rest.len() } else { next };
        visit(pos, rest.get(..end).ok_or(BAD)?)?;
        pos += end;
    }
    Ok(())
}
impl<'a> Elf<'a> {
    pub fn versions(&self) -> Result<Versions<'a>> {
        let mut versions = Versions::default();
        for s in self
            .sections
            .iter()
            .filter(|s| matches!(s.kind, VERSYM | VERNEED | VERDEF))
        {
            let link = self.sections.get(s.link as usize).ok_or(BAD)?;
            if s.kind == VERSYM {
                if link.kind != 11
                    || link.entsize != 24
                    || s.data.len() % 2 != 0
                    || s.size / 2 != link.size / 24
                {
                    return Err(BAD);
                }
                versions.symbols = Some((link.offset as usize, s.data));
                continue;
            }
            if link.kind != 3 {
                return Err(BAD);
            }
            let name = |row: &[u8], at| string(link.data, word(row, at) as u64);
            let width = if s.kind == VERDEF { 20 } else { 16 };
            // lld groups the headers before the auxiliary arrays. Bound total
            // work even if malformed headers point at the same array.
            let child_width = if s.kind == VERDEF { 8 } else { 16 };
            let mut remaining = s.data.len();
            records(s.data, s.info, width, |offset, row| {
                let revision = half(row, 0);
                let aux = word(row, width - 8) as usize;
                if revision != 1 || aux < width {
                    return Err(BAD);
                }
                let count = half(row, if s.kind == VERDEF { 6 } else { 2 });
                remaining = remaining
                    .checked_sub(width + usize::from(count) * child_width)
                    .ok_or(BAD)?;
                let children = s.data.get(offset + aux..).ok_or(BAD)?;
                if s.kind == VERDEF {
                    let mut names = Vec::new();
                    records(children, count.into(), child_width, |i, item| {
                        names.push((offset + aux + i, name(item, 0)?));
                        Ok(())
                    })?;
                    let index = half(row, 4);
                    let name = names.first().ok_or(BAD)?.1;
                    versions.indices.insert(index, (name, false));
                    versions.definitions.push(Definition {
                        offset,
                        revision,
                        flags: half(row, 2),
                        index,
                        hash: word(row, 8),
                        name,
                        parents: names.into_iter().skip(1).collect(),
                    });
                } else {
                    let mut requirements = Vec::new();
                    records(children, count.into(), child_width, |i, item| {
                        let index = half(item, 6) & 0x7fff;
                        let name = name(item, 8)?;
                        versions.indices.insert(index, (name, true));
                        requirements.push(Requirement {
                            offset: offset + aux + i,
                            hash: word(item, 0),
                            flags: half(item, 4),
                            index,
                            name,
                        });
                        Ok(())
                    })?;
                    versions.needs.push(Need {
                        offset,
                        revision,
                        file: name(row, 4)?,
                        requirements,
                    });
                }
                Ok(())
            })?;
        }
        Ok(versions)
    }
}
