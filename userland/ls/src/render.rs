use super::*;
use bu_bytes::ByteSlice;
use std::os::unix::fs::FileTypeExt;

pub(super) fn width(s: &[u8]) -> usize {
    s.units()
        .map(|u| {
            u.scalar()
                .map_or(1, |c| bu_locale::wcwidth(c).max(0) as usize)
        })
        .sum()
}

pub(super) fn quoted_name(style: bu_quote::Style, name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    style.quote_bytes(name.as_bytes())
}

#[test]
fn non_utf8_names_keep_their_bytes() {
    use bu_quote::Style::*;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"child\xff");
    assert_eq!(quoted_name(Literal, name), b"child\xff");
    assert_eq!(quoted_name(Escape, name), br"child\377");
    assert_eq!(quoted_name(C, name), br#""child\377""#);
    assert_eq!(quoted_name(ShellEscape, name), br"'child'$'\377'");
}

fn kind(m: &Metadata) -> (&'static str, &'static str) {
    let mode = m.mode();
    let t = m.file_type();
    if t.is_dir() {
        (
            match mode & 0o1002 {
                0o1002 => "tw",
                0o1000 => "st",
                2 => "ow",
                _ => "di",
            },
            "/",
        )
    } else if t.is_symlink() {
        ("ln", "@")
    } else if t.is_socket() {
        ("so", "=")
    } else if t.is_fifo() {
        ("pi", "|")
    } else if t.is_char_device() {
        ("cd", "")
    } else if t.is_block_device() {
        ("bd", "")
    } else if mode & 0o111 != 0 {
        (
            if mode & 0o4000 != 0 {
                "su"
            } else if mode & 0o2000 != 0 {
                "sg"
            } else {
                "ex"
            },
            "*",
        )
    } else {
        ("fi", "")
    }
}

struct Cell {
    bytes: Vec<u8>,
    width: usize,
    span: (usize, usize),
}
impl Cell {
    fn append(&mut self, bytes: &[u8], len: usize) {
        self.bytes.extend_from_slice(bytes);
        self.width += len
    }
}

impl Listing<'_> {
    fn name(
        &mut self,
        c: &mut Cell,
        name: &std::ffi::OsStr,
        m: Option<&Metadata>,
        entry: Option<&Entry>,
    ) {
        let path = entry.map(|e| e.path.as_path());
        let (key, mark) = m.map_or(("mi", ""), kind);
        let mut quoted = quoted_name(self.o.quote, name);
        if self.o.mask {
            quoted = quoted
                .units()
                .map(|u| u.scalar().unwrap_or('?'))
                .map(|ch| if bu_locale::wcwidth(ch) < 0 { '?' } else { ch })
                .collect::<String>()
                .into_bytes()
        }
        let mut color = key;
        if key == "ln" && self.link_target {
            color = entry
                .and_then(|e| e.link.as_deref())
                .and_then(|link| link.meta.as_ref())
                .map_or("or", |m| kind(m).0);
        }
        let link = path
            .filter(|_| self.o.hyperlink)
            .and_then(|p| std::path::absolute(p).ok());
        if let Some(p) = &link {
            use std::os::unix::ffi::OsStrExt;
            c.append(b"\x1b]8;;file://", 0);
            c.append(self.host.as_encoded_bytes(), 0);
            for &b in p.as_os_str().as_bytes() {
                if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                    c.bytes.push(b)
                } else {
                    let _ = write!(c.bytes, "%{b:02X}");
                }
            }
            c.append(b"\x07", 0);
        }
        let painted = self.colors.paint(color, &quoted);
        if self.o.dired && path.is_some() {
            let start = c.bytes.len()
                + painted
                    .windows(quoted.len().max(1))
                    .position(|w| w == quoted)
                    .unwrap_or(0);
            c.span = (start, start + quoted.len());
        }
        c.append(&painted, width(&quoted));
        if link.is_some() {
            c.append(b"\x1b]8;;\x07", 0)
        }
        let show = match self.o.mark {
            Indicator::None => false,
            Indicator::Slash => mark == "/",
            Indicator::Type => mark != "*",
            Indicator::Classify => true,
        };
        if show && !(mark == "@" && path.is_some() && self.o.format == Format::Long) {
            c.append(mark.as_bytes(), mark.len())
        }
    }
    fn fields(&self, e: &Entry) -> Vec<(OsString, bool)> {
        let o = self.o;
        let m = &e.meta;
        let mut fields = Vec::new();
        if o.inode {
            fields.push((m.ino().to_string().into(), false))
        }
        if o.show_blocks {
            fields.push((o.blocks.format(u128::from(m.blocks()) * 512).into(), false))
        }
        if o.format == Format::Long {
            fields.push((bu_sys::mode_string(m.mode()).into(), true));
            fields.push((m.nlink().to_string().into(), false));
            let owner = || {
                if o.numeric {
                    m.uid().to_string().into()
                } else {
                    bu_sys::owner_name(m.uid()).unwrap_or_else(|| m.uid().to_string().into())
                }
            };
            if o.owner {
                fields.push((owner(), true))
            }
            if o.group {
                let group = if o.numeric {
                    m.gid().to_string().into()
                } else {
                    bu_sys::group_name(m.gid()).unwrap_or_else(|| m.gid().to_string().into())
                };
                fields.push((group, true))
            }
            if o.author {
                fields.push((owner(), true))
            }
        }
        if o.context {
            fields.push(("?".into(), true))
        }
        if o.format == Format::Long {
            let size = if m.file_type().is_char_device() || m.file_type().is_block_device() {
                let dev = m.rdev();
                #[cfg(any(target_os = "macos", target_os = "freebsd"))]
                let (major, minor) = (bu_sys::device::major(dev), bu_sys::device::minor(dev));
                #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
                let (major, minor) = ((dev >> 8) & 0xfff, (dev & 255) | ((dev >> 12) & 0xffffff00));
                format!("{major}, {minor}")
            } else {
                o.size.format(m.len().into())
            };
            fields.push((size.into(), false));
            let time = e
                .timestamp(o.time)
                .and_then(|t| {
                    if let Some(raw) = o.style.as_ref().filter(|s| s.to_str().is_none()) {
                        use std::os::unix::ffi::OsStringExt;
                        let fmt = raw.as_encoded_bytes().strip_prefix(b"+")?;
                        let mut formats = fmt.splitn(2, |&b| b == b'\n');
                        let old = formats.next()?;
                        // Same half-year interval as TimeStyle, including subsecond boundaries.
                        let age = (i128::from(self.now.seconds()) - i128::from(t.seconds()))
                            * 1_000_000_000
                            + i128::from(self.now.nanoseconds())
                            - i128::from(t.nanoseconds());
                        let recent = (0..15_778_476_000_000_000).contains(&age);
                        let pattern = if recent {
                            formats.next().unwrap_or(old)
                        } else {
                            old
                        };
                        let mut value = Vec::new();
                        for chunk in pattern.utf8_chunks() {
                            value.extend_from_slice(
                                self.zone.format(t, chunk.valid()).ok()?.as_bytes(),
                            );
                            value.extend_from_slice(chunk.invalid());
                        }
                        Some(OsString::from_vec(value))
                    } else {
                        self.style
                            .format(&self.zone, t, self.now)
                            .ok()
                            .map(Into::into)
                    }
                })
                .unwrap_or_else(|| "-".into());
            fields.push((time, true))
        }
        fields
    }
    pub(super) fn render(
        &mut self,
        entries: &[Entry],
        dir: bool,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let o = self.o;
        if dir && (o.format == Format::Long || o.show_blocks) {
            let bytes = entries
                .iter()
                .map(|e| u128::from(e.meta.blocks()) * 512)
                .sum();
            let total = format!(
                "{}total {}",
                if o.dired { "  " } else { "" },
                o.blocks.format(bytes)
            );
            self.position += total.len() + 1;
            out.write_all(total.as_bytes())?;
            out.write_all(self.end())?;
        }
        let rows: Vec<_> = entries.iter().map(|e| self.fields(e)).collect();
        let mut widths = vec![0; rows.first().map_or(0, Vec::len)];
        for fields in &rows {
            for ((value, _), w) in fields.iter().zip(&mut widths) {
                *w = (*w).max(width(value.as_encoded_bytes()))
            }
        }
        let align = matches!(o.format, Format::Columns | Format::Across | Format::Long)
            && matches!(
                o.quote,
                bu_quote::Style::Shell | bu_quote::Style::ShellEscape
            )
            && entries
                .iter()
                .any(|e| quoted_name(o.quote, &e.name) != e.name.as_encoded_bytes());
        let mut cells = Vec::new();
        for (entry, fields) in entries.iter().zip(rows) {
            let mut c = Cell {
                bytes: vec![],
                width: 0,
                span: (0, 0),
            };
            if o.dired {
                c.append(b"  ", 2)
            }
            for ((value, left), w) in fields.iter().zip(&widths) {
                let pad = " ".repeat(w - width(value.as_encoded_bytes()));
                if !left {
                    c.append(pad.as_bytes(), pad.len())
                }
                c.append(value.as_encoded_bytes(), width(value.as_encoded_bytes()));
                if *left {
                    c.append(pad.as_bytes(), pad.len())
                }
                c.append(b" ", 1)
            }
            if align && quoted_name(o.quote, &entry.name) == entry.name.as_encoded_bytes() {
                c.append(b" ", 1);
            }
            self.name(&mut c, &entry.name, Some(&entry.meta), Some(entry));
            if let Some(Link {
                target: Some(target),
                meta,
            }) = entry.link.as_deref()
            {
                c.append(b" -> ", 4);
                self.name(&mut c, target.as_os_str(), meta.as_ref(), None)
            }
            cells.push(c);
        }
        if cells.is_empty() {
            return Ok(());
        }
        match o.format {
            Format::Columns | Format::Across => columns(out, &cells, o),
            Format::Comma => {
                let mut pos = 0;
                for (i, c) in cells.iter().enumerate() {
                    if i != 0 {
                        if o.width != 0 && pos + 2 + c.width >= o.width {
                            out.write_all(b",\n")?;
                            pos = 0
                        } else {
                            out.write_all(b", ")?;
                            pos += 2
                        }
                    }
                    out.write_all(&c.bytes)?;
                    pos += c.width;
                }
                out.write_all(self.end())
            }
            _ => {
                for c in cells {
                    if o.dired {
                        self.names
                            .extend([self.position + c.span.0, self.position + c.span.1]);
                        self.position += c.bytes.len() + 1;
                    }
                    out.write_all(&c.bytes)?;
                    out.write_all(self.end())?
                }
                Ok(())
            }
        }
    }
}

// Evaluate candidate column counts against display widths, not encoded
// byte counts. The final column needs neither a gap nor trailing padding.
fn columns(out: &mut impl Write, cells: &[Cell], o: &Options) -> io::Result<()> {
    let n = cells.len();
    let limit = if o.width == 0 {
        n
    } else {
        n.min(o.width / 3 + 1)
    };
    for cols in (1..=limit).rev() {
        let rows = n.div_ceil(cols);
        let across = o.format == Format::Across;
        let col = |i: usize| if across { i % cols } else { i / rows };
        let mut widths = vec![0; cols];
        for (i, c) in cells.iter().enumerate() {
            widths[col(i)] = widths[col(i)].max(c.width)
        }
        if cols > 1 && o.width != 0 && widths.iter().sum::<usize>() + 2 * (cols - 1) >= o.width {
            continue;
        }
        for row in 0..rows {
            let mut pos = 0;
            let mut next = 0;
            for (j, w) in widths.iter().enumerate() {
                let i = if across {
                    row * cols + j
                } else {
                    j * rows + row
                };
                let Some(c) = cells.get(i) else { break };
                while pos < next {
                    // A tab needs a stop past the next column (case across).
                    if o.tab != 0 && next / o.tab > (pos + 1) / o.tab {
                        out.write_all(b"\t")?;
                        pos += o.tab - pos % o.tab
                    } else {
                        out.write_all(b" ")?;
                        pos += 1
                    }
                }
                out.write_all(&c.bytes)?;
                pos += c.width;
                next += w + 2;
            }
            out.write_all(if o.zero { b"\0" } else { b"\n" })?;
        }
        break;
    }
    Ok(())
}
