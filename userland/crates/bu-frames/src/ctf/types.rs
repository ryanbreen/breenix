//! CTF v3 type records, abstract declarators, and member expansion.
use super::{word, Cell, Dict, Result, Write, BAD, HIGH};

#[derive(Clone, Copy)]
pub(super) struct Type<'a> {
    name: u32,
    kind: u32,
    root: bool,
    count: usize,
    value: u32,
    size: u64,
    extra: &'a [u8],
}

// CTF v3 uses long member records once bit offsets can exceed 32 bits.
fn stride(size: u64) -> usize {
    if size >= 1 << 29 {
        16
    } else {
        12
    }
}

pub(super) fn parse(mut b: &[u8]) -> Result<Vec<Type<'_>>> {
    let mut records = Vec::new();
    while !b.is_empty() {
        let (h, rest) = b.split_at_checked(12).ok_or(BAD)?;
        let name = word(h, 0);
        let info = word(h, 4);
        let value = word(h, 8);
        // CTF type information packs a six-bit kind, root flag, and 25-bit count.
        let kind = info >> 26;
        let root = info & (1 << 25) != 0;
        let count = (info & ((1 << 25) - 1)) as usize;
        b = rest;
        let size = if value == u32::MAX {
            let (sz, tail) = b.split_at_checked(8).ok_or(BAD)?;
            b = tail;
            (word(sz, 0) as u64) << 32 | word(sz, 4) as u64
        } else {
            value as u64
        };
        // CTF v3 variable data by kind. Function arguments are padded to an even count.
        let len = match kind {
            0 | 3 | 9..=13 => 0,
            1 | 2 => 4,
            4 => 12,
            5 => 4 * (count + count % 2),
            6 | 7 => stride(size) * count,
            8 => 8 * count,
            14 => 8,
            _ => return Err(BAD),
        };
        let (extra, next) = b.split_at_checked(len).ok_or(BAD)?;
        records.push(Type {
            name,
            kind,
            root,
            count,
            value,
            size,
            extra,
        });
        b = next;
    }
    Ok(records)
}

impl Type<'_> {
    fn next(self) -> Option<u32> {
        match self.kind {
            3 | 10..=13 => Some(self.value),
            4 | 14 => Some(word(self.extra, 0)),
            _ => None,
        }
    }
}

const DEPTH: usize = 64;

pub(super) struct Types<'a> {
    pub dict: &'a Dict<'a>,
    pub parent: Option<&'a Dict<'a>>,
    pub work: &'a Cell<usize>,
}

impl<'a> Types<'a> {
    fn charge(&self, n: usize) -> Result<()> {
        self.work.set(self.work.get().checked_sub(n).ok_or(BAD)?);
        Ok(())
    }

    fn owner(&self, id: u32) -> Result<&'a Dict<'a>> {
        if id & HIGH == self.dict.base {
            Ok(self.dict)
        } else {
            self.parent.filter(|p| p.base == id & HIGH).ok_or(BAD)
        }
    }
    fn get(&self, id: u32) -> Result<Type<'a>> {
        self.charge(1)?;
        let index = (id & !HIGH).checked_sub(1).ok_or(BAD)? as usize;
        self.owner(id)?.types.get(index).copied().ok_or(BAD)
    }

    fn resolve(&self, mut id: u32) -> Result<(u32, Type<'a>)> {
        for _ in 0..DEPTH {
            let t = self.get(id)?;
            if !matches!(t.kind, 10..=13) {
                return Ok((id, t));
            }
            id = t.value;
        }
        Err(BAD)
    }

    fn layout(&self, id: u32, depth: usize) -> Result<(u64, u64)> {
        let child = depth.checked_sub(1).ok_or(BAD)?;
        let t = self.get(id)?;
        Ok(match t.kind {
            3 => (8, 8),
            5 => (0, 8),
            4 => {
                let (size, align) = self.layout(word(t.extra, 0), child)?;
                let len = word(t.extra, 8) as u64;
                (size.checked_mul(len).ok_or(BAD)?, align)
            }
            6 | 7 => {
                // Struct alignment follows the first member. Unions use the maximum.
                let mut align = 0;
                for m in t.extra.chunks_exact(stride(t.size)) {
                    align = align.max(self.layout(word(m, 8), child)?.1);
                    if t.kind == 6 {
                        break;
                    }
                }
                (t.size, align)
            }
            10..=13 => self.layout(t.value, child)?,
            _ => (t.size, t.size),
        })
    }

    // Keep the insertion point inside parentheses for pointers to functions or arrays.
    fn declaration(&self, id: u32, depth: usize) -> Result<Decl> {
        let child = depth.checked_sub(1).ok_or(BAD)?;
        let t = self.get(id)?;
        let mut d = match t.kind {
            3 | 4 | 11..=14 => self.declaration(t.next().ok_or(BAD)?, child)?,
            5 => self.declaration(t.value, child)?,
            _ => {
                let name = self.owner(id)?.name(t.name)?;
                self.charge(name.len())?;
                let tag = match if t.kind == 9 { t.value } else { t.kind } {
                    6 => "struct ",
                    7 => "union ",
                    8 => "enum ",
                    _ => "",
                };
                let text = [tag.as_bytes(), name].concat();
                Decl {
                    at: text.len(),
                    text,
                    suffix: None,
                    pointer: false,
                }
            }
        };
        match t.kind {
            3 => {
                if let Some(at) = d.suffix.take() {
                    d.at = at;
                    if d.text[..at].ends_with(b"*") {
                        d.insert(b"*");
                    } else {
                        d.insert(b"(*)");
                        d.at -= 1;
                    }
                } else {
                    d.space();
                    d.insert(b"*");
                }
                d.pointer = true;
            }
            4 => {
                d.space();
                d.suffix.get_or_insert(d.at);
                d.insert(format!("[{}]", word(t.extra, 8)).as_bytes());
                d.pointer = false;
            }
            5 => {
                d.at = d.text.len();
                d.space();
                d.suffix = Some(d.at);
                d.insert(b"(*) (");
                for (i, arg) in t.extra.chunks_exact(4).take(t.count).enumerate() {
                    if i != 0 {
                        d.insert(b", ");
                    }
                    let arg = word(arg, 0);
                    if arg == 0 {
                        d.insert(b"...");
                    } else {
                        d.insert(&self.declaration(arg, child)?.text);
                    }
                    if d.text.len() > 1024 * 1024 {
                        return Err(BAD);
                    }
                }
                d.insert(b")");
                d.pointer = false;
            }
            11..=13 => {
                let q = match t.kind {
                    11 => "volatile",
                    12 => "const",
                    _ => "restrict",
                };
                if d.pointer {
                    d.space();
                    d.insert(q.as_bytes());
                } else {
                    d.text.splice(..0, q.bytes().chain([b' ']));
                    d.at += q.len() + 1;
                    if let Some(at) = &mut d.suffix {
                        *at += q.len() + 1;
                    }
                }
            }
            _ => (),
        }
        Ok(d)
    }

    fn describe(&self, id: u32, member: bool, out: &mut dyn Write) -> Result<()> {
        let t = self.get(id)?;
        let orphan = self.missing_members(t);
        let (size, align) = if orphan {
            (t.size, 0)
        } else {
            self.layout(id, DEPTH)?
        };
        let base = if t.kind == 14 {
            self.get(word(t.extra, 0))?
        } else {
            t
        };
        write!(out, "{id:#x}: (kind {}) ", base.kind)?;
        out.write_all(&self.declaration(id, DEPTH)?.text)?;
        if t.kind == 14 {
            let slice = word(t.extra, 4);
            let bits = slice >> 16;
            let offset = slice & u16::MAX as u32;
            if offset != 0 || Some(bits as u64) != size.checked_mul(8) {
                if member {
                    write!(out, ":{bits}")?;
                }
                write!(out, " [slice {offset:#x}:{bits:#x}]")?;
            }
        }
        let encoding = if t.kind == 14 {
            self.resolve(word(t.extra, 0))?.1
        } else {
            t
        };
        if matches!(encoding.kind, 1 | 2) {
            write!(out, " (format {:#x})", word(encoding.extra, 0) >> 24)?;
        } else if t.kind == 14 && encoding.kind == 8 {
            write!(out, " (format 0x1)")?;
        }
        if !matches!(t.kind, 5 | 9) {
            write!(out, " (size {size:#x})")?;
        }
        if t.kind != 9 && !orphan {
            write!(out, " (aligned at {align:#x})")?;
        }
        Ok(())
    }

    fn chain(&self, mut id: u32, out: &mut dyn Write) -> Result<()> {
        let braces = !self.get(id)?.root;
        for _ in 0..DEPTH {
            if braces {
                write!(out, "{{")?;
            }
            self.describe(id, false, out)?;
            if braces {
                write!(out, "}}")?;
            }
            match self.get(id)?.next() {
                Some(next) => {
                    id = next;
                    write!(out, " -> ")?;
                }
                None => {
                    writeln!(out)?;
                    return Ok(());
                }
            }
        }
        Err(BAD)
    }

    pub fn named(&self, name: &[u8], id: u32, out: &mut dyn Write) -> Result<()> {
        self.charge(name.len())?;
        write!(out, "    ")?;
        out.write_all(name)?;
        write!(out, " -> ")?;
        self.chain(id, out)
    }

    fn members(
        &self,
        id: u32,
        base: u64,
        indent: usize,
        depth: usize,
        out: &mut dyn Write,
    ) -> Result<()> {
        let (id, t) = self.resolve(id)?;
        if !matches!(t.kind, 6 | 7) {
            return Ok(());
        }
        let child = depth.checked_sub(1).ok_or(BAD)?;
        for m in t.extra.chunks_exact(stride(t.size)) {
            let name = self.owner(id)?.name(word(m, 0))?;
            self.charge(name.len())?;
            let ty = word(m, 8);
            let offset = if m.len() == 16 {
                (word(m, 4) as u64) << 32 | word(m, 12) as u64
            } else {
                word(m, 4) as u64
            };
            let pos = base.checked_add(offset).ok_or(BAD)?;
            write!(out, "{:indent$}[{pos:#x}] ", "")?;
            out.write_all(name)?;
            write!(out, ": ID ")?;
            self.describe(ty, true, out)?;
            writeln!(out)?;
            self.members(ty, pos, indent + 4, child, out)?;
        }
        Ok(())
    }

    // Selecting another child as the parent leaves shared member types
    // unresolved. The tools still show object sizes but omit the member walk.
    fn missing_members(&self, t: Type) -> bool {
        self.dict.base == HIGH
            && self.parent.is_none_or(|p| p.base != 0)
            && matches!(t.kind, 6 | 7)
            && t.extra
                .chunks_exact(stride(t.size))
                .any(|m| word(m, 8) & HIGH == 0)
    }

    pub fn dump(&self, id: u32, out: &mut dyn Write) -> Result<()> {
        let t = self.get(id)?;
        if self.missing_members(t) {
            return Ok(());
        }
        let indent = 4 + format!("{id:#x}: ").len();
        write!(out, "    ")?;
        self.chain(id, out)?;
        if matches!(t.kind, 6 | 7) {
            self.members(id, 0, indent, DEPTH, out)?;
        }
        let enum_id = if t.kind == 14 { word(t.extra, 0) } else { id };
        let t = self.get(enum_id)?;
        if t.kind == 8 {
            for (i, v) in t.extra.chunks_exact(8).enumerate() {
                if t.count > 10 && i >= 5 && i < t.count - 5 {
                    if i == 5 {
                        writeln!(out, "{:indent$}...", "")?;
                    }
                    continue;
                }
                write!(out, "{:indent$}", "")?;
                let name = self.owner(enum_id)?.name(word(v, 0))?;
                self.charge(name.len())?;
                out.write_all(name)?;
                writeln!(out, ": {}", word(v, 4) as i32)?;
            }
        }
        Ok(())
    }
}

struct Decl {
    text: Vec<u8>,
    at: usize,
    suffix: Option<usize>,
    pointer: bool,
}
impl Decl {
    fn insert(&mut self, s: &[u8]) {
        self.text.splice(self.at..self.at, s.iter().copied());
        self.at += s.len();
    }
    fn space(&mut self) {
        if self.text[..self.at]
            .last()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b')')
        {
            self.insert(b" ");
        }
    }
}
