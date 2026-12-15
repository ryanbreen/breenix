use super::*;
use std::os::unix::fs::FileTypeExt;

pub(super) fn width(s: &str) -> usize {
    s.chars()
        .map(|c| bu_locale::wcwidth(c).max(0) as usize)
        .sum()
}

pub(super) fn quoted_name(style: bu_quote::Style, name: &std::ffi::OsStr) -> Vec<u8> {
    use bu_quote::Style::*;
    use std::os::unix::ffi::OsStrExt;
    if let Some(text) = name.to_str() {
        return style.quote(text).into_bytes();
    }
    if style == Literal {
        return name.as_bytes().to_vec();
    }
    // Quote valid spans with the usual rules. Keep a single pair of outer
    // delimiters for C and locale quoting, escaping undecodable bytes in octal.
    let (open, close) = match style {
        C => ("\"", "\""),
        Locale => ("‘", "’"),
        Shell | ShellAlways => ("'", "'"),
        _ => ("", ""),
    };
    let mut out = open.as_bytes().to_vec();
    for chunk in name.as_bytes().utf8_chunks() {
        let text = chunk.valid();
        if !text.is_empty() {
            match style {
                Shell | ShellAlways => {
                    out.extend_from_slice(text.replace('\'', "'\\''").as_bytes())
                }
                ShellEscape => out.extend_from_slice(ShellAlways.quote(text).as_bytes()),
                _ => {
                    let part = style.quote(text);
                    out.extend_from_slice(&part.as_bytes()[open.len()..part.len() - close.len()]);
                }
            }
        }
        if matches!(style, Shell | ShellAlways) {
            out.extend_from_slice(chunk.invalid());
        } else if !chunk.invalid().is_empty() {
            if style == ShellEscape {
                out.extend_from_slice(b"$'");
            }
            for b in chunk.invalid() {
                write!(out, "\\{b:03o}").unwrap();
            }
            if style == ShellEscape {
                out.push(b'\'');
            }
        }
    }
    out.extend_from_slice(close.as_bytes());
    out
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
        path: Option<&Path>,
    ) {
        let (key, mark) = m.map_or(("mi", ""), kind);
        let mut quoted = quoted_name(self.o.quote, name);
        if self.o.mask {
            quoted = String::from_utf8_lossy(&quoted)
                .chars()
                .map(|ch| if bu_locale::wcwidth(ch) < 0 { '?' } else { ch })
                .collect::<String>()
                .into_bytes()
        }
        let mut color = key;
        if key == "ln" && self.link_target {
            color = path
                .and_then(|p| fs::metadata(p).ok())
                .map_or("or", |target| kind(&target).0);
        }
        let link = path
            .filter(|_| self.o.hyperlink)
            .and_then(|p| std::path::absolute(p).ok());
        if let Some(p) = &link {
            use std::os::unix::ffi::OsStrExt;
            let _ = write!(c.bytes, "\x1b]8;;file://{}", self.host);
            for &b in p.as_os_str().as_bytes() {
                if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                    c.bytes.push(b)
                } else {
                    let _ = write!(c.bytes, "%{b:02X}");
                }
            }
            c.append(b"\x1b\\", 0);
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
        c.append(&painted, width(&String::from_utf8_lossy(&quoted)));
        if link.is_some() {
            c.append(b"\x1b]8;;\x1b\\", 0)
        }
        let show = match self.o.mark {
            Indicator::None => false,
            Indicator::Slash => mark == "/",
            Indicator::Type => mark != "*",
            Indicator::Classify => true,
        };
        if show {
            c.append(mark.as_bytes(), mark.len())
        }
    }
    fn fields(&self, e: &Entry) -> Vec<(String, bool)> {
        let o = self.o;
        let m = &e.meta;
        let mut fields = Vec::new();
        if o.inode {
            fields.push((m.ino().to_string(), false))
        }
        if o.show_blocks {
            fields.push((o.blocks.format(u128::from(m.blocks()) * 512), false))
        }
        if o.format == Format::Long {
            fields.push((bu_sys::mode_string(m.mode()), true));
            fields.push((m.nlink().to_string(), false));
            let owner = || {
                if o.numeric {
                    m.uid().to_string()
                } else {
                    bu_sys::owner_name(m.uid()).unwrap_or_else(|| m.uid().to_string())
                }
            };
            if o.owner {
                fields.push((owner(), true))
            }
            if o.group {
                let group = if o.numeric {
                    m.gid().to_string()
                } else {
                    bu_sys::group_name(m.gid()).unwrap_or_else(|| m.gid().to_string())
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
                format!(
                    "{}, {}",
                    (dev >> 8) & 0xfff,
                    (dev & 255) | ((dev >> 12) & 0xffffff00)
                )
            } else {
                o.size.format(m.len().into())
            };
            fields.push((size, false));
            let time = e
                .timestamp(o.time)
                .and_then(|t| self.style.format(&self.zone, t, self.now).ok())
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
                *w = (*w).max(width(value))
            }
        }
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
                let pad = " ".repeat(w - width(value));
                if !left {
                    c.append(pad.as_bytes(), pad.len())
                }
                c.append(value.as_bytes(), width(value));
                if *left {
                    c.append(pad.as_bytes(), pad.len())
                }
                c.append(b" ", 1)
            }
            self.name(&mut c, &entry.name, Some(&entry.meta), Some(&entry.path));
            if o.format == Format::Long && entry.meta.is_symlink() {
                match fs::read_link(&entry.path) {
                    Ok(target) => {
                        c.append(b" -> ", 4);
                        self.name(
                            &mut c,
                            target.as_os_str(),
                            fs::metadata(&entry.path).ok().as_ref(),
                            None,
                        )
                    }
                    Err(e) => self.fail("read symbolic link", &entry.path, &e, 1),
                }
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
                    let step = if o.tab == 0 { 1 } else { o.tab - pos % o.tab };
                    if step > 1 && step <= next - pos {
                        out.write_all(b"\t")?;
                        pos += step
                    } else {
                        out.write_all(b" ")?;
                        pos += 1
                    }
                }
                out.write_all(&c.bytes)?;
                pos += c.width;
                next += w + 2;
            }
            out.write_all(b"\n")?;
        }
        break;
    }
    Ok(())
}
