use super::*;

fn blocks(arg: &OsStr, size: usize) -> Result<usize> {
    let bytes = arg.as_bytes();
    let Some((&last, rest)) = bytes.split_last() else {
        return Err(bad());
    };
    let unit = match last {
        b's' => 512,
        b'K' | b'k' => 1024,
        b'M' | b'm' => 1 << 20,
        b'G' | b'g' => 1 << 30,
        b'T' | b't' => 1usize << 40,
        _ => return number(arg),
    };
    number(OsStr::from_bytes(rest))?
        .checked_mul(unit)
        .map(|n| n / size)
        .ok_or_else(bad)
}

pub(super) fn run(d: &mut Disk, f: &mut File, p: &Parsed<'_>, out: &mut impl Write) -> Result<()> {
    // Keep every existing group's metadata and every allocated block at its
    // current address. No relocation is safe without updating inode pointers.
    let g = d.count - 1;
    let start = d.base(g);
    let mut desc = d.descriptor(f, g)?;
    let bm = long(&desc, 0);
    let im = long(&desc, 4);
    let table = long(&desc, 8);
    let desc_blocks = (d.count * 32).div_ceil(d.size);
    let first = start
        + if d.backup(g) {
            1 + desc_blocks + word(&d.sb, 206)
        } else {
            0
        };
    if bm < first
        || im < first
        || table < first
        || bm == im
        || (table..table + d.table).contains(&bm)
        || (table..table + d.table).contains(&im)
    {
        return Err(bad());
    }
    let mut map = d.block(f, bm)?;
    let used = d.blocks - start;
    let free = (0..used).filter(|&i| !bit(&map, i)).count();
    if free != word(&desc, 12)
        || free > long(&d.sb, 12)
        || (used..d.size * 8).any(|i| !bit(&map, i))
    {
        return Err(bad());
    }
    let high = (0..used)
        .rfind(|&i| bit(&map, i))
        .map_or(start, |i| start + i + 1);
    let limit = high.max(bm + 1).max(im + 1).max(table + d.table);
    // Binary captures with varying file sizes put the 50-block minimum
    // data area after the group's metadata. Occupied data counts toward it.
    let metadata_end = first + 2 + d.table;
    let minimum = limit.max(metadata_end + 50).min(d.blocks);
    if flag(p, "P") {
        return writeln!(out, "Estimated minimum size of the filesystem: {minimum}");
    }
    if word(&d.sb, 58) != 1 || long(&d.sb, 92) & 4 != 0 {
        return Err(Error::other("check the offline filesystem first"));
    }
    let target = if flag(p, "M") {
        minimum
    } else if let Some(arg) = p.operands.get(1) {
        blocks(arg, d.size)?
    } else {
        f.metadata()?.len() as usize / d.size
    };
    if target < minimum && !flag(p, "f") {
        return Err(Error::other(format!(
            "New size smaller than minimum ({minimum})\n"
        )));
    }
    if target < limit
        || target > start + d.per
        || target > u32::MAX as usize
        || target > usize::MAX / d.size
    {
        return Err(Error::other(
            "resize requires moving allocated blocks or changing the group count",
        ));
    }
    if flag(p, "F") {
        f.sync_all()?
    }
    let k = d.size / 1024;
    let same = target == d.blocks;
    if same {
        writeln!(
            io::stderr(),
            "The filesystem is already {target} ({k}k) blocks long.  Nothing to do!\n"
        )?;
    } else {
        write!(out, "Resizing the filesystem on ")?;
        out.write_all(p.operands[0].as_bytes())?;
        writeln!(out, " to {target} ({k}k) blocks.")?;
    }
    let mut changes = undo::Changes::new();
    let old = d.blocks;
    let new_free = long(&d.sb, 12) + target - old;
    let reserved = long(&d.sb, 8).min(old) * target / old;
    put32(&mut d.sb, 4, target);
    put32(&mut d.sb, 8, reserved);
    put32(&mut d.sb, 12, new_free);
    put32(&mut d.sb, 48, now()?);
    if let Some(arg) = value(p, "S") {
        let stride = number(arg)?;
        if stride > 65535 {
            return Err(bad());
        }
        put(&mut d.sb, 356, stride)
    }
    if !same {
        for i in (old.min(target) - start)..(old.max(target) - start) {
            if target < old {
                mark(&mut map, i)
            } else {
                map[i / 8] &= !(1 << (i % 8))
            }
        }
        put(&mut desc, 12, free + target - old);
        changes.insert(bm, map);
    }
    for group in 0..d.count {
        if !d.backup(group) {
            continue;
        }
        let base = d.base(group);
        let mut sb = d.block(f, base)?;
        let at = if group == 0 { 1024 % d.size } else { 0 };
        let slice = &mut sb[at..at + 1024];
        if word(slice, 56) != 0xef53 || long(slice, 4) != old || slice[104..120] != d.sb[104..120] {
            return Err(bad());
        }
        for r in [4..16, 48..52, 356..358] {
            slice[r.clone()].copy_from_slice(&d.sb[r])
        }
        changes.insert(base, sb);
        if !same {
            let block = base + 1 + g * 32 / d.size;
            let mut descriptors = d.block(f, block)?;
            let pos = g * 32 % d.size;
            if descriptors[pos..pos + 12] != desc[..12] {
                return Err(bad());
            }
            descriptors[pos..pos + 32].copy_from_slice(&desc);
            changes.insert(block, descriptors);
        }
    }
    if let Some(path) = value(p, "z") {
        if target < old {
            return Err(Error::other("cannot log a truncated image"));
        }
        undo::save(path, f, d.size, &changes, &d.sb)?
    }
    if target > old && f.metadata()?.len() < (target * d.size) as u64 {
        f.set_len((target * d.size) as u64)?
    }
    let total = changes.len();
    for (i, (block, data)) in changes.into_iter().rev().enumerate() {
        write(f, block * d.size, &data)?;
        if flag(p, "p") && !same {
            writeln!(io::stderr(), "Updating metadata: {}/{total}", i + 1)?;
        }
    }
    f.sync_all()?;
    if target < old {
        f.set_len((target * d.size) as u64)?;
        f.sync_all()?
    }
    if !same {
        write!(out, "The filesystem on ")?;
        out.write_all(p.operands[0].as_bytes())?;
        writeln!(out, " is now {target} ({k}k) blocks long.\n")?;
    }
    Ok(())
}
