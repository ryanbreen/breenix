//! MINIX v1 and v2, little-endian, 1 KiB blocks and zones.
//! Metadata scales with inode and zone counts. Limit images to 1 GiB,
//! inodes to 65535, and traversal to one block per indirect level.
#![forbid(unsafe_code)]
use std::io::{self, Read, Seek, SeekFrom, Write};
const K: usize = 1024;
type Block = [u8; K];
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid MINIX layout or block reference",
    )
}
fn word(b: &[u8], i: usize) -> usize {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap()).into()
}
fn long(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize
}
fn put(b: &mut [u8], i: usize, x: usize) {
    b[i..i + 2].copy_from_slice(&(x as u16).to_le_bytes())
}
fn put32(b: &mut [u8], i: usize, x: usize) {
    b[i..i + 4].copy_from_slice(&(x as u32).to_le_bytes())
}
fn at(f: &mut impl Seek, i: usize) -> io::Result<()> {
    f.seek(SeekFrom::Start(i as u64))?;
    Ok(())
}
fn block(f: &mut (impl Read + Seek), i: usize) -> io::Result<Block> {
    at(f, i * K)?;
    let mut b = [0; K];
    f.read_exact(&mut b)?;
    Ok(b)
}
fn set(b: &mut [u8], i: usize, value: bool) {
    let mask = 1 << (i % 8);
    if value {
        b[i / 8] |= mask
    } else {
        b[i / 8] &= !mask
    }
}
fn bit(b: &[u8], i: usize) -> bool {
    b[i / 8] & (1 << (i % 8)) != 0
}
pub struct Layout {
    pub inodes: usize,
    pub zones: usize,
    pub first: usize,
    pub v2: bool,
    pub names: usize,
    pub clean: bool,
    imap: usize,
    zmap: usize,
}
impl Layout {
    fn width(&self) -> usize {
        if self.v2 {
            64
        } else {
            32
        }
    }
    fn table(&self) -> usize {
        2 + self.imap + self.zmap
    }
    pub fn max_size(&self) -> usize {
        if self.v2 {
            0x7fff_ffff
        } else {
            (7 + 512 + 512 * 512) * K
        }
    }
    pub fn read(f: &mut (impl Read + Seek)) -> io::Result<Self> {
        let b = block(f, 1)?;
        let (v2, names) = match word(&b, 16) {
            0x137f => (false, 14),
            0x138f => (false, 30),
            0x2468 => (true, 14),
            0x2478 => (true, 30),
            _ => return Err(invalid()),
        };
        let x = Self {
            inodes: word(&b, 0),
            zones: if v2 { long(&b, 20) } else { word(&b, 2) },
            first: word(&b, 8),
            v2,
            names,
            clean: word(&b, 18) == 1,
            imap: word(&b, 4),
            zmap: word(&b, 6),
        };
        if x.inodes == 0
            || x.zones > 1 << 20
            || x.first >= x.zones
            || word(&b, 10) != 0
            || x.imap * 8192 <= x.inodes
            || x.zmap * 8192 <= x.zones - x.first
            || x.imap > 8
            || x.zmap > 129
            || x.first < x.table() + (x.inodes * x.width()).div_ceil(K)
            || f.seek(SeekFrom::End(0))? < (x.zones * K) as u64
        {
            return Err(invalid());
        }
        Ok(x)
    }
}
pub fn format(
    f: &mut (impl Read + Write + Seek),
    zones: usize,
    v2: bool,
    names: usize,
    scan: bool,
    count: Option<usize>,
) -> io::Result<Layout> {
    if !(10..=1 << 20).contains(&zones)
        || (!v2 && zones > 65535)
        || !matches!(names, 14 | 30)
        || f.seek(SeekFrom::End(0))? < (zones * K) as u64
    {
        return Err(invalid());
    }
    let per = if v2 { 16 } else { 32 };
    let inodes = count
        .unwrap_or(zones / 3)
        .div_ceil(per)
        .saturating_mul(per)
        .min(65535);
    if inodes == 0 {
        return Err(invalid());
    }
    let imap = (inodes + 1).div_ceil(8192);
    let base = 2 + imap + inodes.div_ceil(per);
    // Each map block removes one data zone and supplies 8192 bits.
    // Bit 0 is reserved, so the last data zone needs a bit of its own.
    let available = zones.checked_sub(base).ok_or_else(invalid)?;
    let zmap = (available + 1).div_ceil(8193);
    let first = base + zmap;
    if first >= zones {
        return Err(invalid());
    }
    let x = Layout {
        inodes,
        zones,
        first,
        v2,
        names,
        clean: true,
        imap,
        zmap,
    };
    if scan {
        f.rewind()?;
        let mut buf = [0; K];
        for _ in 0..zones {
            f.read_exact(&mut buf)?
        }
    }
    let mut sb = [0; K];
    put(&mut sb, 0, inodes);
    if v2 {
        put32(&mut sb, 20, zones)
    } else {
        put(&mut sb, 2, zones)
    }
    put(&mut sb, 4, imap);
    put(&mut sb, 6, zmap);
    put(&mut sb, 8, first);
    put32(&mut sb, 12, x.max_size());
    put(&mut sb, 18, 1);
    put(
        &mut sb,
        16,
        match (v2, names) {
            (false, 14) => 0x137f,
            (false, _) => 0x138f,
            (true, 14) => 0x2468,
            _ => 0x2478,
        },
    );
    // Invalidate the old superblock first. Publish a clean image last.
    f.rewind()?;
    f.write_all(&[0; 2 * K])?;
    for (blocks, valid) in [(imap, inodes), (zmap, zones - first)] {
        let mut bits = vec![255; blocks * K];
        for i in 2..=valid {
            set(&mut bits, i, false)
        }
        f.write_all(&bits)?;
    }
    let mut root = [0; K];
    let entry = names + 2;
    put(&mut root, 0, 0o40755);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as usize;
    if v2 {
        put(&mut root, 2, 2);
        put32(&mut root, 8, entry * 2);
        for i in [12, 16, 20] {
            put32(&mut root, i, now)
        }
        put32(&mut root, 24, first)
    } else {
        put32(&mut root, 4, entry * 2);
        put32(&mut root, 8, now);
        root[13] = 2;
        put(&mut root, 14, first)
    }
    f.write_all(&root)?;
    for _ in x.table() + 1..first {
        f.write_all(&[0; K])?
    }
    let mut dir = [0; K];
    put(&mut dir, 0, 1);
    dir[2] = b'.';
    put(&mut dir, entry, 1);
    dir[entry + 2..entry + 4].copy_from_slice(b"..");
    f.write_all(&dir)?;
    at(f, K)?;
    f.write_all(&sb)?;
    f.flush()?;
    Ok(x)
}
#[derive(Clone, Copy, PartialEq)]
pub enum Repair {
    Never,
    Auto,
    Ask,
}
struct Walk<'a> {
    layout: &'a Layout,
    zones: Vec<bool>,
    links: Vec<usize>,
    pending: Vec<(usize, usize)>,
}
impl Walk<'_> {
    fn visit(
        &mut self,
        f: &mut (impl Read + Seek),
        zone: usize,
        level: usize,
        dir: Option<(usize, usize)>,
        remaining: &mut usize,
    ) -> io::Result<()> {
        let x = self.layout;
        let width = if x.v2 { 4 } else { 2 };
        if zone == 0 {
            *remaining = remaining.saturating_sub(K * (K / width).pow(level as u32));
            return Ok(());
        }
        let fault = if zone < x.first {
            "points into metadata"
        } else if zone >= x.zones {
            "is outside the filesystem"
        } else if std::mem::replace(&mut self.zones[zone], true) {
            "is referenced more than once"
        } else {
            ""
        };
        if !fault.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("zone {zone} {fault}"),
            ));
        }
        if level > 0 {
            let b = block(f, zone)?;
            for i in (0..K).step_by(width) {
                self.visit(
                    f,
                    if x.v2 { long(&b, i) } else { word(&b, i) },
                    level - 1,
                    dir,
                    remaining,
                )?;
            }
        } else {
            if let Some((ino, parent)) = dir {
                let b = block(f, zone)?;
                for e in b[..K.min(*remaining)].chunks_exact(x.names + 2) {
                    let child = word(e, 0);
                    if child == 0 {
                        continue;
                    }
                    if child > x.inodes {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("directory inode {ino} references out-of-range inode {child}"),
                        ));
                    }
                    let name = e[2..].split(|&c| c == 0).next().unwrap_or_default();
                    if name.is_empty()
                        || (name == b"." && child != ino)
                        || (name == b".." && child != parent)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "invalid directory entry in inode {ino} referencing inode {child}"
                            ),
                        ));
                    }
                    if child != 1 && self.links[child] == 0 {
                        self.pending.push((child, ino))
                    }
                    self.links[child] += 1;
                }
            }
            *remaining = remaining.saturating_sub(K);
        }
        Ok(())
    }
}
/// Trace reachable inodes before proposing updates. Invalid pointers,
/// duplicate zones, and malformed directories abort before the first write.
pub fn check(
    f: &mut (impl Read + Write + Seek),
    repair: Repair,
    out: &mut impl Write,
) -> io::Result<u8> {
    let x = Layout::read(f)?;
    let mut walk = Walk {
        layout: &x,
        zones: vec![false; x.zones],
        links: vec![0; x.inodes + 1],
        pending: vec![(1, 1)],
    };
    let mut stored = vec![(0, 0); x.inodes + 1];
    while let Some((ino, parent)) = walk.pending.pop() {
        let pos = x.table() * K + (ino - 1) * x.width();
        at(f, pos)?;
        let mut b = [0; 64];
        f.read_exact(&mut b[..x.width()])?;
        let mode = word(&b, 0);
        let kind = mode & 0xf000;
        if ino == 1 && kind != 0x4000 {
            return Err(invalid());
        }
        stored[ino] = (mode, if x.v2 { word(&b, 2) } else { b[13].into() });
        if matches!(kind, 0x1000 | 0x2000 | 0x6000 | 0xc000) {
            continue;
        }
        if !matches!(kind, 0x4000 | 0x8000 | 0xa000) {
            return Err(invalid());
        }
        let mut size = long(&b, if x.v2 { 8 } else { 4 });
        let dir = (kind == 0x4000).then_some((ino, parent));
        if dir.is_some() && (size < 2 * (x.names + 2) || !size.is_multiple_of(x.names + 2)) {
            return Err(invalid());
        }
        for i in 0usize..if x.v2 { 10 } else { 9 } {
            let zone = if x.v2 {
                long(&b, 24 + i * 4)
            } else {
                word(&b, 14 + i * 2)
            };
            if dir.is_some() && i == 0 && zone == 0 {
                return Err(invalid());
            }
            walk.visit(f, zone, i.saturating_sub(6), dir, &mut size)
                .map_err(|e| io::Error::new(e.kind(), format!("inode {ino}, pointer {i}: {e}")))?;
        }
        if size != 0 {
            return Err(invalid());
        }
    }
    if walk.links[1] < 2 {
        return Err(invalid());
    }
    let mut changed = false;
    let mut errors = false;
    let mut approve = |out: &mut dyn Write| -> io::Result<bool> {
        let yes = match repair {
            Repair::Never => false,
            Repair::Auto => true,
            Repair::Ask => {
                write!(out, "Repair (y/n)? ")?;
                out.flush()?;
                let mut bytes = io::stdin().lock().bytes();
                let answer = bytes.next().transpose()?;
                if answer != Some(10) {
                    for byte in bytes {
                        if byte? == 10 {
                            break;
                        }
                    }
                }
                matches!(answer, Some(b'y' | b'Y' | 10))
            }
        };
        errors |= !yes;
        changed |= yes;
        Ok(yes)
    };
    for (ino, &(mode, old)) in stored.iter().enumerate().skip(1) {
        let n = walk.links[ino];
        if n == 0 || n == old {
            continue;
        }
        if n > if x.v2 { 65535 } else { 255 } {
            return Err(invalid());
        }
        writeln!(
            out,
            "Inode {ino} (mode = {mode:07o}), i_nlinks={old}, counted={n}."
        )?;
        if approve(out)? {
            at(
                f,
                x.table() * K + (ino - 1) * x.width() + if x.v2 { 2 } else { 13 },
            )?;
            f.write_all(&(n as u16).to_le_bytes()[..if x.v2 { 2 } else { 1 }])?;
        }
    }
    for (name, start, blocks, count) in [
        ("Inode", 2, x.imap, x.inodes),
        ("Zone", 2 + x.imap, x.zmap, x.zones - x.first),
    ] {
        let mut bits = vec![0; blocks * K];
        at(f, start * K)?;
        f.read_exact(&mut bits)?;
        let mut modified = false;
        for i in 1..=count {
            let id = if start == 2 { i } else { x.first + i - 1 };
            let used = if start == 2 {
                walk.links[i] > 0
            } else {
                walk.zones[id]
            };
            if used != bit(&bits, i) {
                writeln!(out, "{name} {id}: allocation bitmap disagrees with usage.")?;
                if approve(out)? {
                    set(&mut bits, i, used);
                    modified = true
                }
            }
        }
        if modified {
            at(f, start * K)?;
            f.write_all(&bits)?
        }
    }
    if repair != Repair::Never {
        at(f, K + 18)?;
        f.write_all(&[if errors { 2 } else { 1 }, 0])?;
        f.flush()?;
    }
    if changed {
        writeln!(out,"----------------------------\nFILE SYSTEM HAS BEEN CHANGED\n----------------------------")?
    }
    Ok(if changed { 3 } else { 0 } | if errors { 4 } else { 0 })
}
