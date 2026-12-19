use super::*;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Read,
    Yes,
    Preen,
    Ask,
}
pub struct Report {
    pub label: Vec<u8>,
    pub stats: Stats,
    pub skipped: bool,
    pub lost: bool,
    pub errors: bool,
    pub modified: bool,
    pub problems: Vec<String>,
    pub counts: Option<(usize, usize)>,
    pub fragmented: usize,
}
struct Scan {
    size: usize,
    blocks: usize,
    used: Vec<u8>,
    links: Vec<usize>,
    parents: Vec<usize>,
    children: VecDeque<usize>,
    dirs: Vec<bool>,
    root_space: Option<(usize, usize)>,
    lost: bool,
    dots: u8,
    fragmented: usize,
}
impl Scan {
    fn claim(&mut self, b: usize) -> Result<()> {
        if b >= self.blocks || bit(&self.used, b) {
            return Err(bad());
        }
        mark(&mut self.used, b);
        Ok(())
    }
    fn entries(&mut self, no: usize, block: usize, b: &[u8]) -> Result<()> {
        let mut off = 0;
        while off < b.len() {
            let e = &b[off..];
            if e.len() < 8 {
                return Err(bad());
            }
            let n = long(e, 0);
            let len = word(e, 4);
            let bytes = e[6] as usize;
            if len < 8 + bytes || len > e.len() || len % 4 != 0 || n >= self.links.len() {
                return Err(bad());
            }
            if n != 0 {
                let name = &e[8..8 + bytes];
                if name.is_empty() || name.contains(&0) || name.contains(&b'/') {
                    return Err(bad());
                }
                self.links[n] += 1;
                match name {
                    b"." => {
                        if n != no || self.dots != 0 || off != 0 {
                            return Err(bad());
                        }
                        self.dots = 1;
                    }
                    b".." => {
                        if self.parents[no] != n || self.dots != 1 {
                            return Err(bad());
                        }
                        self.dots = 2;
                    }
                    _ => {
                        if self.dots != 2 || n < 11 {
                            return Err(bad());
                        }
                        if no == 2 && name == b"lost+found" {
                            self.lost = true
                        }
                        if self.dirs[n] {
                            if self.parents[n] != 0 {
                                return Err(bad());
                            }
                            self.parents[n] = no;
                            self.children.push_back(n);
                        }
                    }
                }
                let min = (8 + bytes).next_multiple_of(4);
                if no == 2 && len >= min + 20 {
                    self.root_space = Some((block * self.size + off, min))
                }
            }
            off += len;
        }
        Ok(())
    }
    fn walk(
        &mut self,
        f: &mut File,
        no: usize,
        b: usize,
        depth: usize,
        last: &mut Option<usize>,
    ) -> Result<usize> {
        if b == 0 {
            return Ok(0);
        }
        self.claim(b)?;
        let mut count = 1;
        if depth > 0 {
            for c in read(f, b * self.size, self.size)?.chunks_exact(4) {
                count += self.walk(f, no, long(c, 0), depth - 1, last)?
            }
        } else {
            if self.dirs[no] {
                self.entries(no, b, &read(f, b * self.size, self.size)?)?;
                if self.dots != 2 {
                    return Err(bad());
                }
            }
            if let Some(prev) = *last {
                if prev != usize::MAX && prev + 1 != b {
                    self.fragmented += 1;
                    *last = Some(usize::MAX)
                }
            }
            if *last != Some(usize::MAX) {
                *last = Some(b)
            }
        }
        Ok(count)
    }
}
struct Group {
    base: usize,
    n: usize,
    bm: usize,
    im: usize,
    table: usize,
    blocks: Vec<u8>,
    nodes: Vec<u8>,
    dirs: usize,
}
fn has_super(mut g: usize) -> bool {
    if g <= 1 {
        return true;
    }
    for p in [3, 5, 7] {
        if g % p == 0 {
            while g % p == 0 {
                g /= p
            }
            return g == 1;
        }
    }
    false
}
pub fn check(
    f: &mut File,
    force: bool,
    mode: Mode,
    time: usize,
    mut ask: impl FnMut(&str) -> Result<bool>,
) -> Result<Report> {
    let mut sb = read(f, 1024, 1024)?;
    let blocks = long(&sb, 4);
    let nodes = long(&sb, 0);
    let shift = long(&sb, 24);
    if word(&sb, 56) != 0xef53
        || long(&sb, 76) > 1
        || shift > 2
        || long(&sb, 96) & !2 != 0
        || long(&sb, 100) & !3 != 0
        || long(&sb, 92) & !0x38 != 0
    {
        return Err(bad());
    }
    let size = 1024 << shift;
    let per = long(&sb, 32);
    let first = long(&sb, 20);
    let ipg = long(&sb, 40);
    let isize = if long(&sb, 76) == 0 {
        128
    } else {
        word(&sb, 88)
    };
    if !(11..=LIMIT).contains(&nodes)
        || blocks < 8
        || blocks * size > 1usize << 32
        || blocks * size > f.metadata()?.len() as usize
        || first != usize::from(size == 1024)
        || !(8..=size * 8).contains(&per)
        || !(8..=size * 8).contains(&ipg)
        || !isize.is_power_of_two()
        || !(128..=size).contains(&isize)
    {
        return Err(bad());
    }
    let groups = (blocks - first).div_ceil(per);
    if groups > 512 || groups * ipg != nodes {
        return Err(bad());
    }
    let mut report = Report {
        label: sb[120..136].split(|&b| b == 0).next().unwrap().to_vec(),
        stats: Stats {
            inodes: nodes,
            blocks,
            free: long(&sb, 12),
            unused: long(&sb, 16),
        },
        skipped: false,
        lost: false,
        errors: false,
        modified: false,
        problems: Vec::new(),
        counts: None,
        fragmented: 0,
    };
    if !force
        && word(&sb, 58) == 1
        && report.stats.free < blocks
        && report.stats.unused < nodes
        && (!(1..32768).contains(&word(&sb, 54)) || word(&sb, 52) < word(&sb, 54))
        && (long(&sb, 68) == 0 || time < long(&sb, 64) + long(&sb, 68))
    {
        report.skipped = true;
        return Ok(report);
    }
    let mut scan = Scan {
        size,
        blocks,
        used: vec![0; blocks.div_ceil(8)],
        links: vec![0; nodes + 1],
        parents: vec![0; nodes + 1],
        children: VecDeque::new(),
        dirs: vec![false; nodes + 1],
        root_space: None,
        lost: false,
        dots: 0,
        fragmented: 0,
    };
    let mut desc = read(f, (first + 1) * size, groups * 32)?;
    let mut all = Vec::new();
    let mut addresses = vec![0; nodes + 1];
    let mut order = VecDeque::new();
    for g in 0..groups {
        let base = first + g * per;
        let n = per.min(blocks - base);
        let d = &desc[g * 32..];
        let (bm, im, table) = (long(d, 0), long(d, 4), long(d, 8));
        let len = (ipg * isize).div_ceil(size);
        if bm < base
            || im < base
            || table < base
            || bm >= base + n
            || im >= base + n
            || table + len > base + n
        {
            return Err(bad());
        }
        if long(&sb, 100) & 1 == 0 || has_super(g) {
            let copies = 1 + desc.len().div_ceil(size);
            if copies > n {
                return Err(bad());
            }
            for i in 0..copies {
                scan.claim(base + i)?
            }
        }
        scan.claim(bm)?;
        scan.claim(im)?;
        for i in 0..len {
            scan.claim(table + i)?
        }
        let nodes_map = read(f, im * size, size)?;
        let mut dirs = 0;
        for i in 0..ipg {
            let no = g * ipg + i + 1;
            if !bit(&nodes_map, i) {
                if no <= 10 {
                    return Err(bad());
                }
                continue;
            }
            let addr = table * size + i * isize;
            if no <= 10 && no != 2 && no != 7 {
                // Stop before changing allocations held by an unknown reserved inode.
                let reserved = read(f, addr, 128)?;
                if long(&reserved, 28) != 0 || reserved[40..100].iter().any(|&b| b != 0) {
                    return Err(bad());
                }
                continue;
            }
            let mode = word(&read(f, addr, 2)?, 0) & 0xf000;
            if no == 7 && mode == 0 {
                continue;
            }
            if mode == 0 {
                if no >= 11 && read(f, addr, isize)?.iter().all(|&v| v == 0) {
                    continue;
                }
                return Err(bad());
            }
            addresses[no] = addr;
            if mode == 0x4000 {
                scan.dirs[no] = true;
                dirs += 1
            } else {
                order.push_back(no)
            }
        }
        all.push(Group {
            base,
            n,
            bm,
            im,
            table,
            blocks: read(f, bm * size, size)?,
            nodes: nodes_map,
            dirs,
        })
    }
    if !scan.dirs[2] {
        return Err(bad());
    }
    scan.parents[2] = 2;
    order.push_front(2);
    let mut approve = |msg: &str| {
        if mode != Mode::Ask && !matches!(msg, "Create /lost+found" | "Fix free blocks count") {
            report.problems.push(msg.to_owned());
        }
        match mode {
            Mode::Read => Ok(false),
            Mode::Ask => ask(msg),
            _ => Ok(true),
        }
    };
    let mut edits: Vec<(usize, Vec<u8>)> = Vec::new();
    // Traverse directories parent first. Each directory can enter the queue once.
    while let Some(no) = order.pop_front() {
        let addr = addresses[no];
        let node = read(f, addr, 128)?;
        let kind = word(&node, 0) & 0xf000;
        let ea = long(&node, 104);
        if ea != 0 {
            scan.claim(ea)?;
            let h = read(f, ea * size, 12)?;
            if long(&sb, 92) & 8 == 0
                || long(&h, 0) != 0xea020000
                || long(&h, 4) != 1
                || long(&h, 8) != 1
            {
                return Err(bad());
            }
        }
        if long(&node, 32) & 0x80000 != 0 {
            return Err(bad());
        }
        if !matches!(kind, 0x4000 | 0x8000 | 0xa000) || kind == 0xa000 && long(&node, 4) <= 60 {
            if long(&node, 28) != usize::from(ea != 0) * size / 512 {
                return Err(bad());
            }
            continue;
        }
        if kind == 0x4000
            && (long(&node, 40) == 0 || long(&node, 4) % size != 0 || long(&node, 4) == 0)
        {
            return Err(bad());
        }
        scan.dots = 0;
        let mut last = None;
        let mut count = usize::from(ea != 0);
        for i in 0usize..15 {
            let block = long(&node, 40 + i * 4);
            count += scan.walk(f, no, block, i.saturating_sub(11), &mut last)?;
        }
        let sectors = count * size / 512;
        if long(&node, 28) != sectors {
            if approve(&format!(
                "Inode {no} i_blocks is {}, should be {sectors}.  Fix",
                long(&node, 28)
            ))? {
                edits.push((addr + 28, (sectors as u32).to_le_bytes().to_vec()))
            } else {
                report.errors = true
            }
        }
        order.append(&mut scan.children);
    }
    report.fragmented = scan.fragmented;
    for (no, &addr) in addresses.iter().enumerate() {
        if no < 11 && no != 2 {
            continue;
        }
        if (addr == 0) != (scan.links[no] == 0) || scan.links[no] > 65535 {
            return Err(bad());
        }
        if addr == 0 {
            let group = &mut all[(no - 1) / ipg];
            let i = (no - 1) % ipg;
            if bit(&group.nodes, i) {
                if approve(&format!(
                    "Inode {no} is empty and unreferenced.  Clear bitmap bit"
                ))? {
                    group.nodes[i / 8] &= !(1 << (i % 8));
                    edits.push((group.im * size + i / 8, vec![group.nodes[i / 8]]));
                } else {
                    report.errors = true
                }
            }
            continue;
        }
        let before = word(&read(f, addr + 26, 2)?, 0);
        if before != scan.links[no] {
            if approve(&format!(
                "Inode {no} ref count is {before}, should be {}.  Fix",
                scan.links[no]
            ))? {
                edits.push((addr + 26, (scan.links[no] as u16).to_le_bytes().to_vec()))
            } else {
                report.errors = true
            }
        }
    }
    if !scan.lost && approve("Create /lost+found")? {
        // Directory slack can contain the index or belong to a different hash range.
        if long(&read(f, addresses[2] + 32, 4)?, 0) & 0x1000 != 0 {
            return Err(Error::other(
                "cannot insert /lost+found into an indexed root",
            ));
        }
        if scan.links[2] >= 65535 || long(&sb, 96) & 2 == 0 {
            return Err(bad());
        }
        let (off, min) = scan.root_space.ok_or_else(bad)?;
        let group = &mut all[0];
        let no = (10..ipg).find(|i| !bit(&group.nodes, *i)).ok_or_else(bad)? + 1;
        let b = (first..first + group.n)
            .find(|i| !bit(&scan.used, *i) && !bit(&group.blocks, *i - first))
            .ok_or_else(bad)?;
        let len = word(&read(f, off, 8)?, 4);
        let mut record = vec![0; len - min];
        dirent(&mut record, no, b"lost+found");
        edits.push((off + 4, (min as u16).to_le_bytes().to_vec()));
        edits.push((off + min, record));
        edits.push((
            addresses[2] + 26,
            ((scan.links[2] + 1) as u16).to_le_bytes().to_vec(),
        ));
        edits.push((b * size, directory(size, no)));
        let mut node = vec![0; isize];
        node[..128].copy_from_slice(&inode(size, b, time, false));
        edits.push((group.table * size + (no - 1) * isize, node));
        scan.claim(b)?;
        mark(&mut group.nodes, no - 1);
        mark(&mut group.blocks, b - first);
        group.dirs += 1;
        // Account for the approved allocation before checking for pre-existing drift.
        for p in [12, 14, 16] {
            let old = word(&desc, p);
            let value = if p == 16 {
                old.saturating_add(1).min(u16::MAX as usize)
            } else {
                old.saturating_sub(1)
            };
            put(&mut desc, p, value);
            edits.push(((first + 1) * size + p, desc[p..p + 2].to_vec()));
        }
        edits.push((group.im * size, group.nodes.clone()));
        edits.push((group.bm * size, group.blocks.clone()));
        for p in [12, 16] {
            let v = long(&sb, p).saturating_sub(1);
            put32(&mut sb, p, v)
        }
        report.lost = true;
    }
    let mut free = 0;
    let mut unused = 0;
    for (g, group) in all.iter().enumerate() {
        let mut expected = bitmap(size, group.n, 0);
        let mut used = 0;
        for i in 0..group.n {
            if bit(&scan.used, group.base + i) {
                mark(&mut expected, i);
                used += 1
            }
        }
        if expected != group.blocks {
            if approve(&format!(
                "Group {g} block bitmap differs from allocated blocks.  Fix"
            ))? {
                edits.push((group.bm * size, expected))
            } else {
                report.errors = true
            }
        }
        let left = (0..ipg).filter(|i| !bit(&group.nodes, *i)).count();
        free += group.n - used;
        unused += left;
        let d = &mut desc[32 * g..];
        for (p, v) in [(12, group.n - used), (14, left), (16, group.dirs)] {
            if word(d, p) != v {
                let field = match p {
                    12 => "free blocks",
                    14 => "free inodes",
                    _ => "directories",
                };
                if approve(&format!(
                    "Group {g} {field} count is {}, should be {v}.  Fix",
                    word(d, p)
                ))? {
                    put(d, p, v);
                    edits.push(((first + 1) * size + 32 * g + p, d[p..p + 2].to_vec()))
                } else {
                    report.errors = true
                }
            }
        }
    }
    if long(&sb, 12) != free {
        report.counts = Some((long(&sb, 12), free));
        if approve("Fix free blocks count")? {
            put32(&mut sb, 12, free);
            report.modified = true
        } else if long(&sb, 12) == 0 || long(&sb, 12) > blocks {
            report.errors = true
        }
    }
    if long(&sb, 16) != unused {
        if approve(&format!(
            "Free inodes count wrong ({}, counted={unused}).  Fix",
            long(&sb, 16)
        ))? {
            put32(&mut sb, 16, unused);
            report.modified = true
        } else if mode != Mode::Read {
            report.errors = true
        }
    }
    report.modified |= !edits.is_empty();
    report.stats.free = long(&sb, 12);
    report.stats.unused = long(&sb, 16);
    if mode != Mode::Read && (!report.errors || report.modified) {
        put(&mut sb, 58, 0);
        write(f, 1024, &sb)?;
        f.sync_all()?;
        for (pos, b) in edits {
            write(f, pos, &b)?
        }
        f.sync_all()?;
        // Accepted edits persist even when another repair was declined.
        if report.errors {
            return Ok(report);
        }
        put(&mut sb, 58, 1);
        put(&mut sb, 52, 0);
        put32(&mut sb, 48, time);
        put32(&mut sb, 64, time);
        write(f, 1024, &sb)?;
        f.sync_all()?;
    }
    Ok(report)
}
