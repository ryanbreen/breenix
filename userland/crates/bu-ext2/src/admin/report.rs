use super::*;

fn features(bits: usize, names: &[(usize, &str)]) -> String {
    let list = names
        .iter()
        .filter_map(|&(bit, name)| (bits & bit != 0).then_some(name))
        .collect::<Vec<_>>();
    if list.is_empty() {
        "(none)".into()
    } else {
        list.join(" ")
    }
}
fn extent_ranges(map: &[u8], count: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < count && bit(map, i) {
            i += 1
        }
        let start = i;
        while i < count && !bit(map, i) {
            i += 1
        }
        (i > start).then_some((start, i))
    })
}
impl Disk {
    pub(super) fn header(&self, out: &mut impl Write) -> Result<()> {
        let sb = &self.sb;
        for (key, bytes, fallback) in [
            ("Filesystem volume name:", &sb[120..136], "<none>"),
            ("Last mounted on:", &sb[136..200], "<not available>"),
        ] {
            let text = field(bytes);
            write!(out, "{key:<26}")?;
            out.write_all(if text.is_empty() {
                fallback.as_bytes()
            } else {
                text
            })?;
            writeln!(out)?;
        }
        let uuid = Uuid(sb[104..120].try_into().unwrap());
        let rev = long(sb, 76);
        let flags = long(sb, 92) | long(sb, 96) << 8 | long(sb, 100) << 16;
        writeln!(
            out,
            "Filesystem UUID:          {}",
            if uuid.0 == [0; 16] {
                "<none>".into()
            } else {
                uuid.to_string()
            }
        )?;
        writeln!(out, "Filesystem magic number:  0xEF53")?;
        writeln!(
            out,
            "Filesystem revision #:    {rev} ({})",
            if rev == 0 { "original" } else { "dynamic" }
        )?;
        writeln!(
            out,
            "Filesystem features:      {}",
            features(
                flags,
                &[
                    (1, "dir_prealloc"),
                    (2, "imagic_inodes"),
                    (8, "ext_attr"),
                    (16, "resize_inode"),
                    (32, "dir_index"),
                    (512, "filetype"),
                    (65536, "sparse_super"),
                    (131072, "large_file"),
                    (262144, "btree_dir")
                ]
            )
        )?;
        let fs_flags = long(sb, 352);
        if fs_flags != 0 {
            writeln!(
                out,
                "Filesystem flags:         {} ",
                features(
                    fs_flags,
                    &[
                        (1, "signed_directory_hash"),
                        (2, "unsigned_directory_hash"),
                        (4, "test_filesystem")
                    ]
                )
            )?;
        }
        writeln!(
            out,
            "Default mount options:    {}",
            features(
                long(sb, 256),
                &[
                    (1, "debug"),
                    (2, "bsdgroups"),
                    (4, "user_xattr"),
                    (8, "acl"),
                    (16, "uid16"),
                    (256, "nobarrier"),
                    (512, "block_validity"),
                    (1024, "discard"),
                    (2048, "nodelalloc")
                ]
            )
        )?;
        let state = word(sb, 58);
        writeln!(
            out,
            "Filesystem state:         {}{}",
            if state & 1 != 0 { "clean" } else { "not clean" },
            if state & 2 != 0 { " with errors" } else { "" }
        )?;
        writeln!(
            out,
            "Errors behavior:          {}",
            match word(sb, 60) {
                1 => "Continue",
                2 => "Remount read-only",
                3 => "Panic",
                _ => "Unknown",
            }
        )?;
        writeln!(
            out,
            "Filesystem OS type:       {}",
            match long(sb, 72) {
                0 => "Linux",
                1 => "Hurd",
                2 => "Masix",
                3 => "FreeBSD",
                4 => "Lites",
                _ => "Unknown",
            }
        )?;
        for (k, v) in [
            ("Inode count:", long(sb, 0)),
            ("Block count:", self.blocks),
            ("Reserved block count:", long(sb, 8)),
        ] {
            writeln!(out, "{k:<26}{v}")?
        }
        if long(sb, 584) != 0 {
            writeln!(out, "Overhead clusters:        {}", long(sb, 584))?;
        }
        for (k, v) in [
            ("Free blocks:", long(sb, 12)),
            ("Free inodes:", long(sb, 16)),
            ("First block:", self.first),
            ("Block size:", self.size),
            ("Fragment size:", self.size),
        ] {
            writeln!(out, "{k:<26}{v}")?
        }
        if word(sb, 206) != 0 {
            writeln!(out, "Reserved GDT blocks:      {}", word(sb, 206))?
        }
        for (k, v) in [
            ("Blocks per group:", self.per),
            ("Fragments per group:", long(sb, 36)),
            ("Inodes per group:", self.ipg),
            ("Inode blocks per group:", self.table),
        ] {
            writeln!(out, "{k:<26}{v}")?
        }
        let zone = zone();
        let date = |secs: usize| {
            Timestamp::new(secs as i64, 0)
                .and_then(|t| zone.format(t, "%a %b %e %T %Y"))
                .map_err(|_| bad())
        };
        if long(sb, 264) > 0 {
            writeln!(out, "Filesystem created:       {}", date(long(sb, 264))?)?
        }
        writeln!(
            out,
            "Last mount time:          {}",
            if long(sb, 44) == 0 {
                "n/a".into()
            } else {
                date(long(sb, 44))?
            }
        )?;
        writeln!(out, "Last write time:          {}", date(long(sb, 48))?)?;
        writeln!(out, "Mount count:              {}", word(sb, 52))?;
        writeln!(out, "Maximum mount count:      {}", word(sb, 54) as i16)?;
        writeln!(out, "Last checked:             {}", date(long(sb, 64))?)?;
        let interval = long(sb, 68);
        let mut remain = interval;
        let mut parts = Vec::new();
        for (unit, label) in [
            (2592000, "month"),
            (604800, "week"),
            (86400, "day"),
            (3600, "hour"),
            (60, "minute"),
            (1, "second"),
        ] {
            let n = remain / unit;
            remain %= unit;
            if n != 0 {
                parts.push(format!("{n} {label}{}", if n == 1 { "" } else { "s" }))
            }
        }
        writeln!(
            out,
            "Check interval:           {interval} ({})",
            if interval == 0 {
                "<none>".into()
            } else {
                parts.join(" ")
            }
        )?;
        if interval > 0 {
            writeln!(
                out,
                "Next check after:         {}",
                date(long(sb, 64) + interval)?
            )?
        }
        for (key, kind, off) in [("uid", "user", 80), ("gid", "group", 82)] {
            let id = word(sb, off);
            let name = if id == 0 {
                Some(OsString::from("root"))
            } else if off == 80 {
                bu_sys::owner_name(id as u32)
            } else {
                bu_sys::group_name(id as u32)
            };
            write!(out, "Reserved blocks {key}:      {id} ({kind} ")?;
            out.write_all(name.as_deref().unwrap_or(OsStr::new("unknown")).as_bytes())?;
            writeln!(out, ")")?
        }
        if rev != 0 {
            writeln!(out, "First inode:              {}", long(sb, 84))?;
            writeln!(out, "Inode size:               {}", word(sb, 88))?;
            if word(sb, 88) > 128 {
                writeln!(out, "Required extra isize:     {}", word(sb, 348))?;
                writeln!(out, "Desired extra isize:      {}", word(sb, 350))?;
            }
        }
        if sb[252] != 0 || long(sb, 92) & 32 != 0 {
            let hash = match sb[252] {
                0 => "legacy",
                1 => "half_md4",
                2 => "tea",
                _ => "unknown",
            };
            writeln!(out, "Default directory hash:   {hash}")?;
        }
        let seed = Uuid(sb[236..252].try_into().unwrap());
        if seed.0 != [0; 16] {
            writeln!(out, "Directory Hash Seed:      {seed}")?;
        }
        Ok(())
    }
    pub(super) fn groups(
        &self,
        f: &mut File,
        out: &mut impl Write,
        compact: bool,
        hex: bool,
    ) -> Result<()> {
        if compact {
            writeln!(out, "group:block:super:gdt:bbitmap:ibitmap:itable")?
        }
        let num = |v: usize| {
            if hex {
                format!("0x{v:04x}")
            } else {
                v.to_string()
            }
        };
        for g in 0..self.count {
            let d = self.descriptor(f, g)?;
            let base = self.base(g);
            let count = self.per.min(self.blocks - base);
            let (bm, im, it) = (long(&d, 0), long(&d, 4), long(&d, 8));
            let desc = (self.count * 32).div_ceil(self.size);
            let gdt = format!("{}-{}", num(base + 1), num(base + desc));
            if compact {
                let fields = if self.backup(g) {
                    format!("{}:{gdt}", num(base))
                } else {
                    "-1:-1".into()
                };
                writeln!(
                    out,
                    "{g}:{}:{fields}:{}:{}:{}",
                    num(base),
                    num(bm),
                    num(im),
                    num(it)
                )?;
                continue;
            }
            if g == 0 {
                writeln!(out)?;
            }
            writeln!(
                out,
                "Group {g}: (Blocks {}-{})",
                num(base),
                num(base + count - 1)
            )?;
            if self.backup(g) {
                writeln!(
                    out,
                    "  {} superblock at {}, Group descriptors at {gdt}",
                    if g == 0 { "Primary" } else { "Backup" },
                    num(base)
                )?;
                let extra = word(&self.sb, 206);
                if extra > 0 {
                    writeln!(
                        out,
                        "  Reserved GDT blocks at {}-{}",
                        num(base + desc + 1),
                        num(base + desc + extra)
                    )?
                }
            }
            writeln!(out, "  Block bitmap at {} (+{})", num(bm), bm - base)?;
            writeln!(out, "  Inode bitmap at {} (+{})", num(im), im - base)?;
            writeln!(
                out,
                "  Inode table at {}-{} (+{})",
                num(it),
                num(it + self.table - 1),
                it - base
            )?;
            writeln!(
                out,
                "  {} free blocks, {} free inodes, {} directories",
                word(&d, 12),
                word(&d, 14),
                word(&d, 16)
            )?;
            for (name, block, n, first) in [
                ("blocks", bm, count, base),
                ("inodes", im, self.ipg, g * self.ipg + 1),
            ] {
                let map = read(f, block * self.size, self.size)?;
                write!(out, "  Free {name}: ")?;
                for (i, (a, b)) in extent_ranges(&map, n).enumerate() {
                    if i > 0 {
                        write!(out, ", ")?
                    }
                    write!(out, "{}", num(a + first))?;
                    if b > a + 1 {
                        write!(out, "-{}", num(b - 1 + first))?
                    }
                }
                writeln!(out)?
            }
        }
        Ok(())
    }
    pub(super) fn fragmentation(
        &self,
        f: &mut File,
        out: &mut impl Write,
        path: &OsStr,
        kib: Option<usize>,
    ) -> Result<()> {
        let scale = self.size / 1024;
        if kib.is_some_and(|k| !k.is_power_of_two() || k < scale || k > u32::MAX as usize) {
            return Err(Error::other("invalid chunk size"));
        }
        let chunk = kib.unwrap_or(scale) / scale;
        let (mut min, mut max, mut free, mut extents, mut chunks) = (self.blocks, 0, 0, 0, 0);
        let mut hist = std::collections::BTreeMap::new();
        for g in 0..self.count {
            let d = self.descriptor(f, g)?;
            let base = self.base(g);
            let map = read(f, long(&d, 0) * self.size, self.size)?;
            for (a, b) in extent_ranges(&map, self.per.min(self.blocks - base)) {
                let n = b - a;
                min = min.min(n);
                max = max.max(n);
                extents += 1;
                free += n;
                chunks += ((base + b) / chunk).saturating_sub((base + a).div_ceil(chunk));
                let row = hist.entry((n * scale).ilog2()).or_insert((0, 0));
                row.0 += 1;
                row.1 += n;
            }
        }
        write!(out, "Device: ")?;
        out.write_all(path.as_bytes())?;
        writeln!(
            out,
            "\nBlocksize: {} bytes\nTotal blocks: {}\nFree blocks: {free} ({:.1}%)\n",
            self.size,
            self.blocks,
            100. * free as f64 / self.blocks as f64
        )?;
        if kib.is_some() {
            let total = self.blocks / chunk + 1;
            writeln!(out,"Chunksize: {} bytes ({chunk} blocks)\nTotal chunks: {total}\nFree chunks: {chunks} ({:.1}%)\n",chunk*self.size,100.*chunks as f64/total as f64)?
        }
        if extents == 0 {
            return Ok(());
        }
        writeln!(out,"Min. free extent: {} KB \nMax. free extent: {} KB\nAvg. free extent: {} KB\nNum. free extent: {extents}\n",min*scale,max*scale,free*scale/extents)?;
        writeln!(out,"HISTOGRAM OF FREE EXTENT SIZES:\nExtent Size Range :  Free extents   Free Blocks  Percent")?;
        let size = |k: u32| {
            format!(
                "{:5}{}",
                1usize << (k % 10),
                ["K", "M", "G", "T", "P"][k as usize / 10]
            )
        };
        for (k, (n, blocks)) in hist {
            writeln!(
                out,
                "{}...{}-  :{n:14}{blocks:14}{:8.2}%",
                size(k),
                size(k + 1),
                100. * blocks as f64 / free as f64
            )?
        }
        Ok(())
    }
}
