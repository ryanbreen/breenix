use super::*;

const END: &[u8] = b"@ (comment above this line)";
const ARCHIVE: &[u8] = b"@ (zip file comment below this line)";
fn print_note(out: &mut impl Write, note: &[u8]) -> Result<()> {
    if note.is_empty() {
        return Ok(());
    }
    for &b in note {
        if b == b'@' || b == b'\\' {
            out.write_all(b"\\")?
        }
        if b != b'\r' {
            out.write_all(&[b])?
        }
    }
    out.write_all(b"\n")
}
fn comment(lines: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.extend(b"\r\n")
        }
        let mut chars = line.iter().copied();
        while let Some(c) = chars.next() {
            out.push(if c == b'\\' {
                chars.next().unwrap_or(c)
            } else {
                c
            })
        }
    }
    out
}
impl Archive {
    pub(super) fn notes(&self) -> Result<()> {
        let mut out = io::stdout().lock();
        for i in &self.items {
            out.write_all(b"@ ")?;
            line(&mut out, &i.entry.name)?;
            print_note(&mut out, &i.entry.comment)?;
            line(&mut out, END)?;
        }
        line(&mut out, ARCHIVE)?;
        print_note(&mut out, &self.comment)
    }
    pub(super) fn edit(&mut self, data: &[u8]) -> Result<()> {
        let lines: Vec<_> = data
            .split_inclusive(|&b| b == b'\n')
            .map(|s| {
                let s = s.strip_suffix(b"\n").unwrap_or(s);
                s.strip_suffix(b"\r").unwrap_or(s)
            })
            .collect();
        let mut rest = &lines[..];
        let mut next = 0;
        while let Some((&head, tail)) = rest.split_first() {
            if head == ARCHIVE {
                self.comment = comment(tail);
                break;
            }
            let name = head
                .strip_prefix(b"@ ")
                .ok_or_else(|| bad("invalid note"))?;
            next += self.items[next..]
                .iter()
                .position(|i| i.entry.name == name)
                .ok_or_else(|| bad("unknown member"))?;
            let e = &mut self.items[next].entry;
            next += 1;
            rest = tail;
            if let Some(new) = rest.first().and_then(|s| s.strip_prefix(b"@=")) {
                if new.is_empty() || new.contains(&0) || new.len() > PATH_LIMIT {
                    return Err(bad("invalid new name"));
                }
                e.name = new.to_vec();
                rest = &rest[1..];
            }
            let end = rest
                .iter()
                .position(|s| *s == END)
                .ok_or_else(|| bad("unterminated note"))?;
            e.comment = comment(&rest[..end]);
            rest = &rest[end + 1..];
        }
        Ok(())
    }
    pub(super) fn split(&mut self, dest: &Path, a: &Args) -> Result<()> {
        let overhead = 22 + self.comment.len() as u64;
        let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
        let mut order: Vec<_> = (0..self.items.len()).collect();
        if !a.has(b's') {
            order.sort_by_key(|&i| std::cmp::Reverse(self.items[i].cost()))
        }
        let mut used = 0;
        for i in order {
            let n = self.items[i].cost();
            if n + overhead > a.limit {
                return Err(bad("member too large to split"));
            }
            used += n;
            let target = if a.has(b's') {
                groups.last_mut().filter(|g| g.0 + n <= a.limit)
            } else {
                groups.iter_mut().find(|g| g.0 + n <= a.limit)
            };
            if let Some(g) = target {
                g.0 += n;
                g.1.push(i)
            } else {
                groups.push((n + overhead, vec![i]))
            }
        }
        let count = groups.len();
        if count == 0 {
            return Err(bad("empty archive"));
        }
        let test = a.has(b't');
        let mut out = io::stdout().lock();
        if !a.has(b'q') {
            let efficiency = used.div_ceil(a.limit - overhead) * 100 / count as u64;
            writeln!(
                out,
                "{count} zip files {} be made ({efficiency}% efficiency)",
                if test { "would" } else { "will" }
            )?
        }
        if test {
            return Ok(());
        }
        let width = count.to_string().len();
        let stem = dest
            .file_stem()
            .ok_or_else(|| bad("invalid archive name"))?
            .as_bytes();
        for (k, (_, mut indices)) in groups.into_iter().enumerate() {
            indices.sort_unstable();
            let mut name = stem[..stem.len().min(8usize.saturating_sub(width))].to_vec();
            name.extend(format!("{:0width$}.zip", k + 1).bytes());
            let file = a.dir.join(path(&name));
            if !a.has(b'q') {
                out.write_all(b"creating: ")?;
                line(&mut out, file.as_os_str().as_bytes())?
            }
            if let Err(e) = self.save(&file, &indices, false) {
                let Some(Create(cause)) = e.get_ref().and_then(|x| x.downcast_ref()) else {
                    return Err(e);
                };
                let reason = bu_diag::file_error(cause);
                eprintln!("zipsplit error: {reason}");
                let lines: &[&[u8]] = &[
                    b"zipsplit error: Could not create output file (",
                    file.as_os_str().as_bytes(),
                    b")\n",
                ];
                return Err(fail(out, lines, 15));
            }
        }
        Ok(())
    }
    pub(super) fn info(&self, name: &[u8], a: &Args) -> Result<()> {
        let mut w = io::stdout().lock();
        let terminal = w.is_terminal();
        let zone = zone();
        let names = a.has(b'1') || a.has(b'2');
        let show = (!a.has(b'h') && !a.has(b't')) || a.flags.iter().any(|b| b"12sml".contains(b));
        let summary = !names && show && a.paths.len() == 1;
        if !a.has(b'1') && (summary || a.has(b'h')) {
            w.write_all(b"Archive:  ")?;
            line(&mut w, &shown(name, terminal))?;
            let size = self
                .source
                .as_ref()
                .ok_or_else(|| bad("missing archive"))?
                .metadata()?
                .len();
            writeln!(
                w,
                "Zip file size: {size} bytes, number of entries: {}",
                self.items.len()
            )?;
        }
        if a.has(b'z') && !self.comment.is_empty() {
            line(&mut w, &remark(&self.comment, terminal))?
        }
        let (mut n, mut total, mut packed) = (0, 0, 0);
        for item in &self.items {
            let e = &item.entry;
            let found = |p: &Vec<u8>| {
                if a.has(b'C') {
                    bu_walk::matches_bytes(
                        &p.to_ascii_lowercase(),
                        &e.name.to_ascii_lowercase(),
                        false,
                    )
                } else {
                    bu_walk::matches_bytes(p, &e.name, false)
                }
            };
            if (a.paths.len() > 1 && !a.paths[1..].iter().any(found)) || a.exclude.iter().any(found)
            {
                continue;
            }
            total += e.size;
            packed += e.compressed;
            n += 1;
            if !show {
                continue;
            }
            if !names {
                let mut mode = String::from(if e.kind == DIR {
                    "d"
                } else if e.kind == SYM {
                    "l"
                } else {
                    "-"
                });
                for (i, c) in "rwxrwxrwx".chars().enumerate() {
                    mode.push(if e.mode & (256 >> i) != 0 { c } else { '-' })
                }
                let version = e.creator & 255;
                let system = if e.creator >> 8 == 3 { "unx" } else { "fat" };
                let kind = if e.attr & 1 != 0 { 't' } else { 'b' };
                let mut ext = if e.extra.is_empty() { '-' } else { 'x' };
                if e.flags & 8 != 0 {
                    ext = if ext == 'x' { 'X' } else { 'l' }
                }
                let method = match e.method {
                    0 => "stor",
                    8 => ["defN", "defX", "defF", "defS"][usize::from(e.flags >> 1 & 3)],
                    12 => "bzip",
                    14 => "lzma",
                    _ => "unkn",
                };
                let fmt = if a.has(b'T') {
                    "%Y%m%d.%H%M%S"
                } else {
                    "%y-%b-%d %H:%M"
                };
                let date = e
                    .timestamp(&zone)
                    .and_then(|t| zone.format(t, fmt).ok())
                    .unwrap_or_default();
                write!(
                    w,
                    "{mode}  {}.{} {system} {:8} {kind}{ext} ",
                    version / 10,
                    version % 10,
                    e.size
                )?;
                if a.has(b'l') {
                    write!(w, "{:8} ", e.compressed)?
                } else if a.has(b'm') {
                    write!(w, "{:3.0}% ", ratio(e.size, e.compressed))?
                }
                write!(w, "{method} {date} ")?;
            }
            line(&mut w, &shown(&e.name, terminal))?
        }
        if !a.has(b'1') && (summary || a.has(b't')) {
            writeln!(
                w,
                "{n} file{}, {total} bytes uncompressed, {packed} bytes compressed: {:5.1}%",
                if n == 1 { "" } else { "s" },
                ratio(total, packed)
            )?
        }
        if n == 0 && !self.items.is_empty() {
            return Err(bad("no matching entries"));
        }
        Ok(())
    }
}
fn ratio(raw: u64, packed: u64) -> f64 {
    if raw == 0 {
        0.0
    } else {
        100.0 * (1.0 - packed as f64 / raw as f64)
    }
}
