//! The loaded part of an executable: its program headers and the bytes they map.
use super::{
    parts::{Part, ALLOC},
    *,
};

const LOAD: u32 = 1;

/// Copy the image, with zeros where a section was removed. With `hollow`, only the
/// sections that kept their contents take space.
pub(super) fn image(elf: &Elf, parts: &mut [Part], gone: &[bool], hollow: bool) -> Result<Vec<u8>> {
    let table = elf.phoff as usize;
    let first = table + elf.programs.len() * 56;
    let mut end = first;
    if hollow {
        end = end.max(pack(elf, parts, first as u64)? as usize);
    } else {
        for p in &elf.programs {
            end = end.max(p.offset.saturating_add(p.filesz) as usize)
        }
    }
    let outside = || bad("a segment extends beyond the file");
    let mut data = elf.bytes.get(..first).ok_or_else(outside)?.to_vec();
    if hollow {
        rewrite::grow(&mut data, end, 0)?;
    } else {
        data.extend(elf.bytes.get(first..end).ok_or_else(outside)?);
        for (s, _) in elf
            .sections
            .iter()
            .zip(gone)
            .filter(|(s, g)| **g && s.kind != 8)
        {
            if let Some(bytes) = data.get_mut(s.offset as usize..(s.offset + s.size) as usize) {
                bytes.fill(0)
            }
        }
    }
    for (i, p) in elf.programs.iter().enumerate() {
        let members: Vec<usize> = (0..elf.sections.len())
            .filter(|&n| {
                let s = &elf.sections[n];
                s.flags & ALLOC != 0
                    && s.addr >= p.addr
                    && s.addr - p.addr < p.memsz
                    && (s.flags & 0x400 == 0 || p.kind == 7 || s.kind != 8)
            })
            .collect();
        let live: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&n| !parts[n].gone)
            .collect();
        let row = table + i * 56;
        let mut put = |at: usize, value: u64| {
            data[row + at..row + at + 8].copy_from_slice(&value.to_le_bytes())
        };
        let Some(&head) = live.first() else {
            if !members.is_empty() {
                // Nothing is left for the segment to describe.
                [(8, 0), (24, 0), (32, 0), (40, 0), (48, 8)]
                    .iter()
                    .for_each(|&(at, v)| put(at, v));
            } else if let Some(l) = elf.programs.iter().find(|l| {
                l.kind == LOAD && p.kind == 6 && p.addr >= l.addr && p.addr - l.addr < l.memsz
            }) {
                // The program headers move with the segment that maps them.
                let mapped = |n: &usize| {
                    let s = &elf.sections[*n];
                    parts[*n].mapped && s.addr >= l.addr && s.addr - l.addr < l.memsz
                };
                if let Some(n) = (0..elf.sections.len()).find(mapped) {
                    let from = elf.sections[n].addr;
                    put(16, p.addr.wrapping_add(parts[n].addr.wrapping_sub(from)));
                    let lma = parts[n].lma.wrapping_sub(load_address(elf, from));
                    put(24, p.paddr.wrapping_add(lma));
                }
            }
            continue;
        };
        let (from, to) = (&elf.sections[head], &parts[head]);
        let vma = to.addr.wrapping_sub(from.addr);
        let lma = to.lma.wrapping_sub(load_address(elf, from.addr));
        for &n in &live {
            let (old, new) = (&elf.sections[n], &parts[n]);
            if new.addr.wrapping_sub(old.addr) != vma
                || new.lma.wrapping_sub(load_address(elf, old.addr)) != lma
            {
                return Err(bad("cannot move part of a loaded segment"));
            }
        }
        put(16, p.addr.wrapping_add(vma));
        put(24, p.paddr.wrapping_add(lma));
        if hollow {
            // A segment that maps the headers starts with them.
            let start = if p.kind == LOAD && p.offset < first as u64 {
                p.offset
            } else {
                parts[head].offset
            };
            let stop = live
                .iter()
                .filter(|&&n| parts[n].kind != 8)
                .map(|&n| parts[n].offset + parts[n].size)
                .max()
                .unwrap_or(start);
            put(8, start);
            put(32, stop.max(start) - start);
        }
    }
    Ok(data)
}

fn load_address(elf: &Elf, addr: u64) -> u64 {
    elf.programs
        .iter()
        .find(|p| p.kind == LOAD && addr >= p.addr && addr - p.addr < p.memsz)
        .map_or(addr, |p| p.paddr.wrapping_add(addr - p.addr))
}

/// Give each section of a hollow image an offset. A page that holds nothing takes
/// no space, and an offset still agrees with its address modulo the page size.
fn pack(elf: &Elf, parts: &mut [Part], first: u64) -> Result<u64> {
    let (mut end, mut last) = (first, first);
    for p in elf.programs.iter().filter(|p| p.kind == LOAD) {
        let page = p.align.max(1);
        let base = if p.offset < first {
            p.offset
        } else {
            end + (p.addr % page + page - end % page) % page
        };
        let mut at = base.max(first.min(base + p.filesz.max(1)));
        for part in parts
            .iter_mut()
            .filter(|s| s.live() && s.mapped && s.addr >= p.addr && s.addr - p.addr < p.memsz)
        {
            if part.kind == 8 {
                part.offset = at;
            } else {
                part.offset = base + (part.addr - p.addr);
                at = part.offset + part.size;
                last = last.max(at);
            }
        }
        end = last;
    }
    Ok(last)
}
