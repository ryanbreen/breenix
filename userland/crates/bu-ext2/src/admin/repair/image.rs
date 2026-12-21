use super::*;

// The compact image stores the superblock, descriptors, concatenated inode
// tables, and packed bitmaps. Leave machine identification fields blank.
fn compact(d: &Disk, f: &mut File, path: &OsStr, to: &mut File) -> Result<()> {
    let mut header = vec![0; d.size];
    put32(&mut header, 0, 0x7f2bb710);
    store(&mut header[4..20], b"Ext2 Image 1.0");
    store(&mut header[124..188], path.as_bytes());
    header[188..204].copy_from_slice(&d.sb[104..120]);
    put32(&mut header, 204, d.size);
    put32(&mut header, 248, now()?);
    let desc = (d.count * 32).div_ceil(d.size);
    let tables = (2 + desc) * d.size;
    let blocks = tables + d.count * d.table * d.size;
    let inodes = blocks + (d.per * d.count).div_ceil(8 * d.size) * d.size;
    let end = inodes + (d.ipg * d.count).div_ceil(8 * d.size) * d.size;
    if end > u32::MAX as usize || d.per % 8 != 0 || d.ipg % 8 != 0 {
        return Err(bad());
    }
    for (i, v) in [d.size, tables, inodes, blocks].into_iter().enumerate() {
        put32(&mut header, 284 + i * 4, v)
    }
    to.set_len(0)?;
    to.set_len(end as u64)?;
    write(to, 0, &header)?;
    write(to, d.size, &d.sb)?;
    for i in 0..desc {
        write(to, (2 + i) * d.size, &d.block(f, d.first + 1 + i)?)?
    }
    for g in 0..d.count {
        let gd = d.descriptor(f, g)?;
        for i in 0..d.table {
            write(
                to,
                tables + (g * d.table + i) * d.size,
                &d.block(f, long(&gd, 8) + i)?,
            )?;
        }
        for (off, start, bytes) in [(0, blocks, d.per / 8), (4, inodes, d.ipg / 8)] {
            write(to, start + g * bytes, &d.block(f, long(&gd, off))?[..bytes])?;
        }
    }
    to.sync_all()
}

// Mark direct directory data, indirect maps, and external attribute blocks.
// Limit recursion to the three levels defined by classic ext2.
fn collect(
    d: &Disk,
    f: &mut File,
    map: &mut [u8],
    block: usize,
    level: usize,
    dir: bool,
) -> Result<()> {
    if block == 0 || (level == 0 && !dir) {
        return Ok(());
    }
    if block >= d.blocks {
        return Err(bad());
    }
    if bit(map, block) {
        return Ok(());
    }
    mark(map, block);
    if level > 0 && (level > 1 || dir) {
        for ptr in d.block(f, block)?.chunks_exact(4) {
            collect(d, f, map, long(ptr, 0), level - 1, dir)?
        }
    }
    Ok(())
}

fn selected(d: &Disk, f: &mut File, all: bool) -> Result<Vec<u8>> {
    if d.blocks * d.size > 1usize << 32 {
        return Err(bad());
    }
    let mut map = vec![0; d.blocks.div_ceil(8)];
    for g in 0..d.count {
        let gd = d.descriptor(f, g)?;
        let start = d.base(g);
        if all {
            let m = d.block(f, long(&gd, 0))?;
            for i in 0..d.per.min(d.blocks - start) {
                if bit(&m, i) {
                    mark(&mut map, start + i)
                }
            }
            continue;
        }
        if d.backup(g) {
            for b in start..start + 1 + (d.count * 32).div_ceil(d.size) + word(&d.sb, 206) {
                if b >= d.blocks {
                    return Err(bad());
                }
                mark(&mut map, b)
            }
        }
        mark(&mut map, long(&gd, 0));
        mark(&mut map, long(&gd, 4));
        let used = d.block(f, long(&gd, 4))?;
        for i in 0..d.table {
            let table = long(&gd, 8) + i;
            let bytes = d.block(f, table)?;
            for (j, inode) in bytes.chunks_exact(d.inode_bytes()).enumerate() {
                let n = i * (d.size / d.inode_bytes()) + j;
                if n >= d.ipg || !bit(&used, n) {
                    continue;
                }
                mark(&mut map, table);
                let kind = word(inode, 0) >> 12;
                collect(d, f, &mut map, long(inode, 104), 0, true)?;
                if matches!(kind, 4 | 8 | 10) && long(inode, 28) > 0 {
                    for slot in 0usize..15 {
                        collect(
                            d,
                            f,
                            &mut map,
                            long(inode, 40 + 4 * slot),
                            slot.saturating_sub(11),
                            kind != 8,
                        )?
                    }
                }
            }
        }
    }
    Ok(map)
}

pub(super) fn run(d: &Disk, f: &mut File, p: &Parsed<'_>, out: &mut impl Write) -> Result<()> {
    let dest = p.operands[1];
    if !flag(p, "r") {
        if p.options
            .iter()
            .any(|o| matches!(o.name, "a" | "c" | "n" | "p"))
            || dest == "-"
        {
            return Err(Error::other("raw mode required"));
        }
        let mut to = destination(f, dest)?;
        return compact(d, f, p.operands[0], &mut to);
    }
    let selected = selected(d, f, flag(p, "a"))?;
    let compare = flag(p, "c");
    let dry = flag(p, "n");
    let size = d.blocks * d.size;
    let mut file = if dest == "-" {
        if dry || compare {
            return Err(Error::other("file output required"));
        }
        None
    } else {
        let to = destination(f, dest)?;
        if !compare && !dry {
            to.set_len(0)?;
        }
        if !dry || to.metadata()?.len() == 0 {
            to.set_len(size as u64)?
        }
        Some(to)
    };
    let zeros = vec![0; d.size];
    let mut count = 0;
    for i in 0..d.blocks {
        if !bit(&selected, i) {
            if file.is_none() {
                out.write_all(&zeros)?
            }
            continue;
        }
        let buf = d.block(f, i)?;
        let pos = i * d.size;
        if let Some(to) = &mut file {
            if buf == zeros && !compare {
                continue;
            }
            if compare && read(to, pos, d.size)? == buf {
                continue;
            }
            if dry {
                writeln!(out, "Writing block {i}")?
            } else {
                write(to, pos, &buf)?
            }
        } else {
            out.write_all(&buf)?
        }
        count += 1
    }
    if flag(p, "p") {
        writeln!(io::stderr(), "Copied {count} blocks")?
    }
    if let Some(to) = file {
        to.sync_all()?
    }
    Ok(())
}
