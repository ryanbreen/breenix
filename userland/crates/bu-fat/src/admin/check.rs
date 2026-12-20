use super::*;
use std::collections::BTreeSet;

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn file_path(path: &[u8], e: &[u8]) -> Vec<u8> {
    let mut full = Vec::from(path);
    full.push(b'/');
    let trim = |s: &[u8]| s.iter().rposition(|&b| b != 32).map_or(0, |i| i + 1);
    full.extend(&e[..trim(&e[..8])]);
    if e[8] != 32 {
        full.push(b'.');
        full.extend(&e[8..8 + trim(&e[8..11])])
    }

    full
}

impl Disk {
    fn set_entry(&mut self, n: usize, value: usize) {
        match self.bits {
            12 => {
                let offset = n + n / 2;
                let shift = 4 * (n % 2);
                let other = word(&self.fat, offset) & !(0xfff << shift);
                put(&mut self.fat, offset, other | (value << shift));
            }
            16 => put(&mut self.fat, n * 2, value),
            _ => {
                let high = long(&self.fat, n * 4) & 0xf0000000;
                put32(&mut self.fat, n * 4, high | value);
            }
        }
    }
    fn free_chain(&mut self, mut n: usize) {
        loop {
            let next = self.entry(n);
            self.set_entry(n, 0);
            if next >= self.end() {
                break;
            }
            n = next;
        }
    }

    fn summary(&self, f: &mut File, free: usize, out: &mut impl Write) -> Result<Option<usize>> {
        if self.bits != 32 {
            return Ok(None);
        }
        let sector = word(&self.boot, 48);
        if matches!(sector, 0 | 65535) {
            return Ok(None);
        }
        if sector >= self.reserved || sector == word(&self.boot, 50) {
            return Err(bad());
        }
        let offset = sector * self.sector;
        let info = read(f, offset, 512)?;
        if long(&info, 0) != 0x41615252
            || long(&info, 484) != 0x61417272
            || long(&info, 508) != 0xaa550000
        {
            return Err(bad());
        }
        let old = long(&info, 488);
        if old == free {
            return Ok(None);
        }
        if old == u32::MAX as usize {
            writeln!(out, "Free cluster summary uninitialized (should be {free})")?;
        } else {
            writeln!(out, "Free cluster summary wrong ({old} vs. really {free})")?;
        }
        writeln!(out, "  Auto-correcting.")?;
        Ok(Some(offset + 488))
    }
    fn verbose(&self, out: &mut impl Write) -> Result<()> {
        let b = &self.boot;
        let size = self.sector;
        let cluster = self.cluster;
        writeln!(
            out,
            "Checking we can access the last sector of the filesystem\nBoot sector contents:"
        )?;
        write!(out, "System ID \"")?;
        out.write_all(&b[3..11])?;
        writeln!(
            out,
            "\"\nMedia byte 0x{:02x} ({})",
            b[21],
            if b[21] == 248 { "hard disk" } else { "floppy" }
        )?;
        writeln!(
            out,
            "{size:10} bytes per logical sector\n{cluster:10} bytes per cluster"
        )?;
        writeln!(
            out,
            "{:10} reserved sector{}",
            self.reserved,
            plural(self.reserved)
        )?;
        writeln!(
            out,
            "First FAT starts at byte {} (sector {})",
            self.reserved * size,
            self.reserved
        )?;
        writeln!(
            out,
            "{:10} FAT{}, {} bit entries",
            self.copies,
            plural(self.copies),
            self.bits
        )?;
        writeln!(
            out,
            "{:10} bytes per FAT (= {} sectors)",
            self.fat.len(),
            self.fat.len() / size
        )?;
        if self.bits == 32 {
            writeln!(
                out,
                "Root directory start at cluster {}",
                self.root_cluster()
            )?
        } else {
            writeln!(
                out,
                "Root directory starts at byte {} (sector {})",
                self.root * size,
                self.root
            )?;
            writeln!(out, "{:10} root directory entries", self.root_entries)?
        }
        writeln!(
            out,
            "Data area starts at byte {} (sector {})",
            self.data * size,
            self.data
        )?;
        writeln!(
            out,
            "{:10} data clusters ({} bytes)",
            self.count,
            self.count * cluster
        )?;
        writeln!(out, "{} sectors/track, {} heads", word(b, 24), word(b, 26))?;
        writeln!(
            out,
            "{:10} hidden sectors\n{:10} sectors total",
            long(b, 28),
            self.total
        )
    }
    fn scan(&self, f: &mut File, out: &mut impl Write, list: bool, verbose: bool) -> Result<Scan> {
        let mut used = vec![false; self.count + 2];
        let mut dirs = vec![(self.root_cluster(), Vec::new())];
        let mut files = 0;
        let mut sizes = Vec::new();
        let mut tails = Vec::new();
        let mut released = 0;
        let mut names = BTreeSet::new();
        let mut slots = Vec::new();
        while let Some((start, path)) = dirs.pop() {
            let mut entries = Vec::new();
            self.directory(f, start, &mut used, |pos, e| {
                if e[0] == 0 || e[0] == 229 {
                    if path.is_empty() && slots.len() < 10000 {
                        slots.push(pos)
                    }
                    return Ok(());
                }
                if e[11] == 15 || &e[..11] == b".          " || &e[..11] == b"..         " {
                    return Ok(());
                }
                if path.is_empty() && e[..4].eq_ignore_ascii_case(b"FSCK") {
                    names.insert(e[..11].to_ascii_uppercase());
                }
                files += 1;
                if e[11] & 8 != 0 {
                    if !path.is_empty() || e[11] & 16 != 0 {
                        return Err(bad());
                    }
                    return Ok(());
                }
                let mut cluster = word(e, 26);
                if self.bits == 32 {
                    cluster |= word(e, 20) << 16
                }
                let dir = e[11] & 16 != 0;
                let bytes = long(e, 28);
                let mut full = Vec::new();
                if list || dir {
                    full = file_path(&path, e);
                    if full.len() > 4096 {
                        return Err(bad());
                    }
                    if list {
                        write!(out, "Checking file ")?;
                        out.write_all(&full)?;
                        writeln!(out)?
                    }
                }
                if dir {
                    if !self.valid(cluster) || bytes != 0 || dirs.len() >= 65536 {
                        return Err(bad());
                    }
                    dirs.push((cluster, full))
                } else if cluster != 0 || bytes != 0 {
                    if entries.len() >= 1 << 20 {
                        return Err(bad());
                    }
                    entries.push((cluster, bytes, pos, <[u8; 11]>::try_from(&e[..11]).unwrap()))
                }
                Ok(())
            })?;
            for (cluster, bytes, pos, name) in entries {
                let need = bytes.div_ceil(self.cluster);
                let mut keep = 0;
                let mut seen = 0;
                let n = if cluster == 0 {
                    0
                } else {
                    self.walk(cluster, &mut used, |c| {
                        seen += 1;
                        if seen == need {
                            keep = c
                        }
                        Ok(())
                    })?
                };
                if n == need {
                    continue;
                }
                out.write_all(&file_path(&path, &name))?;
                let size = bytes.min(n * self.cluster);
                let prefix = if n < need {
                    sizes.push((pos + 28, size as u32));
                    ""
                } else {
                    released += n - need;
                    tails.push((
                        pos,
                        keep,
                        if keep == 0 { cluster } else { self.entry(keep) },
                    ));
                    "> "
                };
                writeln!(out, "\n  File size is {bytes} bytes, cluster chain length is {prefix}{} bytes.\n  Truncating file to {size} bytes.", n.min(need) * self.cluster)?;
            }
        }
        if verbose {
            writeln!(out, "Checking for unused clusters.")?
        }
        // An orphan can be recovered only when its chain has a unique
        // head, ends at EOC, and shares no clusters with a live file.
        let mut incoming = vec![false; used.len()];
        let mut lost = 0;
        let mut allocated = 0;
        for n in 2..used.len() {
            let v = self.entry(n);
            if v == 0 {
                continue;
            }
            allocated += 1;
            if used[n] || v == self.end() - 1 {
                continue;
            }
            lost += 1;
            if v < self.end() {
                if !self.valid(v) || used[v] || incoming[v] {
                    return Err(bad());
                }
                incoming[v] = true;
            }
        }
        let mut chains = Vec::new();
        let mut found = 0;
        for n in 2..used.len() {
            if !used[n] && !incoming[n] && self.entry(n) != 0 && self.entry(n) != self.end() - 1 {
                let count = self.walk(n, &mut used, |_| Ok(()))?;
                found += count;
                if chains.len() >= 10000 || count * self.cluster > u32::MAX as usize {
                    return Err(bad());
                }
                chains.push((n, count * self.cluster))
            }
        }
        if lost != found {
            return Err(Error::other("cycle in unused cluster chain"));
        }
        Ok(Scan {
            files,
            allocated: allocated - released,
            sizes,
            tails,
            lost,
            chains,
            slots,
            names,
        })
    }
}

struct Scan {
    sizes: Vec<(usize, u32)>,
    tails: Vec<(usize, usize, usize)>,
    files: usize,
    allocated: usize,
    lost: usize,
    chains: Vec<(usize, usize)>,
    slots: Vec<usize>,
    names: BTreeSet<Vec<u8>>,
}
impl Scan {
    fn recover(&self, f: &mut File) -> Result<()> {
        if self.chains.len() > self.slots.len() {
            return Err(Error::other("not enough free directory entries"));
        }
        let mut names = (0..10000)
            .map(|i| format!("FSCK{i:04}REC"))
            .filter(|s| !self.names.contains(s.as_bytes()));
        let mut changes = Vec::new();
        for (&(first, len), &offset) in self.chains.iter().zip(&self.slots) {
            let mut entry = [0; 32];
            entry[..11].copy_from_slice(names.next().ok_or_else(bad)?.as_bytes());
            put(&mut entry, 20, first >> 16);
            put(&mut entry, 26, first);
            put32(&mut entry, 28, len);
            changes.push((offset, entry))
        }
        for (off, e) in changes {
            write(f, off, &e)?
        }
        Ok(())
    }
}
pub(super) fn run(args: &[OsString], out: &mut impl Write) -> Result<u8> {
    let usage = |msg| Error::new(io::ErrorKind::InvalidInput, msg);
    let mut specs = vec![
        Spec::new("help", None, Arg::Flag),
        Spec::new("variant", None, Arg::Required),
        Spec::new("c", Some('c'), Arg::Required),
    ];
    let flags = "napyvVblfr";
    specs.extend(
        flags
            .char_indices()
            .map(|(i, c)| Spec::short_only(&flags[i..i + 1], c)),
    );
    let p =
        bu_opt::getopt_native(&specs, args).map_err(|_| usage("invalid or unsupported option"))?;
    let has = |name| p.options.iter().any(|o| o.name == name);
    if has("help") {
        writeln!(out,"Usage: fsck.fat [-n | -a | -p | -y | -r] [-bflvV] IMAGE\nCheck FAT chains. Use -n to inspect, -a, -p, or -y to recover lost chains,\n-b for the boot sector, -l to list files, -v for details, and -V to verify.")?;
        return Ok(0);
    }
    if p.options.iter().any(|o| match o.name {
        "variant" => o.value != Some(OsStr::new("standard")),
        "c" => o.value != Some(OsStr::new("850")),
        _ => false,
    }) {
        return Err(bad());
    }
    let [path] = p.operands.as_slice() else {
        return Err(usage("expected one image"));
    };
    let auto = has("a") || has("p") || has("y");
    let readonly = has("n") || has("b");
    if readonly && auto || has("r") && (auto || readonly) {
        return Err(usage("conflicting repair modes"));
    }
    writeln!(out, "fsck.fat 4.2 (2021-01-31)")?;
    let mut f = if readonly {
        File::open(path)?
    } else {
        bu_probe::image(Path::new(path), true)?
    };
    let mut disk = Disk::load(&mut f)?;
    if has("v") {
        disk.verbose(out)?
    }
    if has("b") {
        return Ok(0);
    }
    if has("V") {
        writeln!(out, "Starting check/repair pass.")?
    }
    let scan = disk.scan(&mut f, out, has("l"), has("v"))?;
    let mut files = scan.files;
    let mut used = scan.allocated;
    let recover = auto || has("f");
    if !recover {
        used -= scan.lost;
    }
    let free = disk.count - used;
    let flags = if disk.bits == 32 { 65 } else { 37 };
    let dirty = disk.boot[flags] & 1 != 0;
    if dirty {
        writeln!(out, "Dirty bit is set. Fs was not properly unmounted and some data may be corrupt.\n Automatically removing dirty bit.")?;
    }
    if scan.lost > 0 {
        let n = scan.lost;
        let count = scan.chains.len();
        write!(
            out,
            "Reclaimed {n} unused cluster{} ({} bytes)",
            plural(n),
            n * disk.cluster
        )?;
        if recover {
            write!(out, " in {count} chain{}", plural(count))?
        }
        writeln!(out, ".")?;
    }
    let summary = disk.summary(&mut f, free, out)?;
    let changed = !scan.sizes.is_empty()
        || !scan.tails.is_empty()
        || dirty
        || scan.lost != 0
        || summary.is_some();
    let mut repair = false;
    if changed {
        if readonly {
            writeln!(out, "\nLeaving filesystem unchanged.")?;
        } else {
            writeln!(out, "\n*** Filesystem was changed ***")?;
            if auto {
                writeln!(out, "Writing changes.")?;
                repair = true;
            } else {
                write!(out, "The changes have not yet been written, you can still choose to leave the\nfilesystem unmodified:\n1) Write changes\n2) Leave filesystem unchanged\n[12?q]? ")?;
                out.flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                writeln!(out, "{}", answer.trim())?;
                repair = answer.trim() == "1";
            }
        }
        if repair {
            if recover {
                scan.recover(&mut f)?;
                files += scan.chains.len();
            } else {
                for &(head, _) in &scan.chains {
                    disk.free_chain(head);
                }
            }
            // All chains have been checked for cycles and shared clusters.
            for &(offset, size) in &scan.sizes {
                write(&mut f, offset, &size.to_le_bytes())?;
            }
            for &(pos, keep, tail) in &scan.tails {
                if keep == 0 {
                    if disk.bits == 32 {
                        write(&mut f, pos + 20, &[0; 2])?;
                    }
                    write(&mut f, pos + 26, &[0; 2])?;
                } else {
                    disk.set_entry(keep, disk.end() + 7);
                }
                disk.free_chain(tail);
            }
            if !scan.tails.is_empty() || (!recover && scan.lost != 0) {
                for i in 0..disk.copies {
                    write(
                        &mut f,
                        disk.reserved * disk.sector + i * disk.fat.len(),
                        &disk.fat,
                    )?;
                }
            }
            if let Some(offset) = summary {
                write(&mut f, offset, &(free as u32).to_le_bytes())?;
            }
            if dirty {
                write(&mut f, flags, &[disk.boot[flags] & !1])?;
            }
            f.sync_all()?;
        }
    }
    if has("V") {
        writeln!(out, "Starting verification pass.")?;
        let verified = Disk::load(&mut f)?.scan(&mut f, out, false, false)?;
        if repair
            && (verified.lost != 0
                || !verified.sizes.is_empty()
                || !verified.tails.is_empty()
                || verified.allocated != used)
        {
            return Err(Error::other("verification failed"));
        }
    }
    out.write_all(path.as_bytes())?;
    writeln!(out, ": {files} files, {used}/{} clusters", disk.count)?;
    Ok(u8::from(changed))
}
