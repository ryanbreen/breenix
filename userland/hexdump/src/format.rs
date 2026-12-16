use bu_fmt::escape::{expand, Mode};
use std::io::{self, Write};

fn bad() -> io::Error {
    io::Error::other("bad format")
}

struct Field {
    literal: Vec<u8>,
    spec: String,
    code: String,
    bytes: usize,
    width: usize,
}

struct Unit {
    repeat: Option<usize>,
    fields: Vec<Field>,
    final_only: bool,
    size: usize,
}

pub struct Format(Vec<Unit>);

fn count(text: &str) -> io::Result<usize> {
    text.trim()
        .parse()
        .ok()
        .filter(|n| (1..=1048576).contains(n))
        .ok_or_else(bad)
}

impl Unit {
    fn parse(head: &str, text: &[u8]) -> io::Result<Self> {
        let (times, size) = head
            .split_once('/')
            .map_or((head, None), |(r, n)| (r, Some(n)));
        let repeat = if times.trim().is_empty() {
            None
        } else {
            Some(count(times)?)
        };
        let size = size.map(count).transpose()?;
        let mut fields = Vec::new();
        let mut src = text;
        let mut literal = Vec::new();
        let mut final_only = false;
        while let Some(split) = src.iter().position(|&b| b == b'%') {
            let prefix = &src[..split];
            let tail = &src[split + 1..];
            expand(&mut literal, prefix, Mode::Format)?;
            if let Some(rest) = tail.strip_prefix(b"%") {
                literal.push(b'%');
                src = rest;
                continue;
            }
            let n = tail
                .iter()
                .take_while(|b| b.is_ascii_digit() || b"#- +.".contains(b))
                .count();
            let rest = &tail[n..];
            let layout = std::str::from_utf8(&tail[..n]).map_err(|_| bad())?;
            let width = layout
                .trim_start_matches(['#', '-', '+', ' '])
                .split('.')
                .next()
                .unwrap_or("");
            let width = if width.is_empty() {
                0
            } else {
                width
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n <= 1048576)
                    .ok_or_else(bad)?
            };
            let len = if rest.starts_with(b"_a") || rest.starts_with(b"_A") {
                3
            } else if rest.starts_with(b"_") {
                2
            } else {
                1
            };
            let code = std::str::from_utf8(rest.get(..len).ok_or_else(bad)?).map_err(|_| bad())?;
            src = &rest[len..];
            let bytes = match code {
                "_ax" | "_ad" | "_ao" => 0,
                "_Ax" | "_Ad" | "_Ao" => {
                    final_only = true;
                    0
                }
                "c" | "_p" | "_c" | "_u" => 1,
                "s" => size
                    .or_else(|| layout.split_once('.').and_then(|(_, p)| count(p).ok()))
                    .ok_or_else(bad)?,
                "d" | "i" | "o" | "u" | "x" | "X" => size.unwrap_or(4),
                "e" | "E" | "f" | "g" | "G" => size.unwrap_or(8),
                _ => return Err(bad()),
            };
            if code != "s" && !matches!(bytes, 0 | 1 | 2 | 4 | 8) {
                return Err(bad());
            }
            fields.push(Field {
                literal: std::mem::take(&mut literal),
                spec: format!("%{layout}"),
                code: code.into(),
                bytes,
                width,
            })
        }
        expand(&mut literal, src, Mode::Format)?;
        if !literal.is_empty() {
            fields.push(Field {
                literal,
                spec: String::new(),
                code: String::new(),
                bytes: 0,
                width: 0,
            })
        }
        let used = fields.iter().map(|f| f.bytes).sum::<usize>();
        if size.is_some_and(|n| n != used) {
            return Err(bad());
        }
        Ok(Self {
            repeat,
            fields,
            final_only,
            size: used,
        })
    }
}

impl Format {
    pub fn parse(text: impl AsRef<[u8]>) -> io::Result<Self> {
        let mut text = text.as_ref();
        let mut units = Vec::new();
        while !text.trim_ascii().is_empty() {
            let quote = text.iter().position(|&b| b == b'"').ok_or_else(bad)?;
            let head = std::str::from_utf8(&text[..quote]).map_err(|_| bad())?;
            let rest = &text[quote + 1..];
            let mut escaped = false;
            let end = rest
                .iter()
                .copied()
                .position(|b| {
                    let done = b == b'"' && !escaped;
                    escaped = b == b'\\' && !escaped;
                    done
                })
                .ok_or_else(bad)?;
            units.push(Unit::parse(head.trim(), &rest[..end])?);
            text = &rest[end + 1..];
        }
        if units.is_empty() {
            return Err(bad());
        }
        Ok(Self(units))
    }
    pub fn size(&self) -> usize {
        self.0
            .iter()
            .map(|u| u.size.saturating_mul(u.repeat.unwrap_or(1)))
            .fold(0, usize::saturating_add)
    }
    pub fn print(
        &self,
        out: &mut impl Write,
        offset: u64,
        data: &[u8],
        block: usize,
        finish: bool,
    ) -> io::Result<()> {
        let mut pos = 0;
        let mut trailer = false;
        for (index, u) in self.0.iter().enumerate() {
            trailer |= u.final_only;
            if trailer != finish {
                continue;
            }
            let times = u.repeat.unwrap_or_else(|| {
                if index + 1 == self.0.len() && u.size > 0 {
                    (block - pos) / u.size
                } else {
                    1
                }
            });
            for i in 0..times {
                for (j, f) in u.fields.iter().enumerate() {
                    let mut lit = f.literal.as_slice();
                    if times > 1
                        && i + 1 == times
                        && j + 1 == u.fields.len()
                        && f.code.is_empty()
                        && lit.last().is_some_and(u8::is_ascii_whitespace)
                    {
                        lit = &lit[..lit.len() - 1]
                    }
                    out.write_all(lit)?;
                    if f.code.is_empty() {
                        continue;
                    }
                    let available = &data[pos.min(data.len())..(pos + f.bytes).min(data.len())];
                    if f.bytes > 0 && available.is_empty() {
                        write!(out, "{:width$}", "", width = f.width)?
                    } else {
                        f.render(out, offset + pos as u64, available)?
                    }
                    pos += f.bytes;
                }
            }
        }
        Ok(())
    }
}

impl Field {
    fn render(&self, out: &mut impl Write, addr: u64, data: &[u8]) -> io::Result<()> {
        let code = self.code.as_str();
        if code == "s" || code == "c" {
            let end = if code == "s" {
                data.iter().position(|&b| b == 0).unwrap_or(data.len())
            } else {
                1
            };
            let spaces = vec![b' '; self.width.saturating_sub(end)];
            if !self.spec.contains('-') {
                out.write_all(&spaces)?
            }
            out.write_all(&data[..end])?;
            if self.spec.contains('-') {
                out.write_all(&spaces)?
            }
            return Ok(());
        }
        let mut buf = [0; 8];
        buf[..data.len()].copy_from_slice(data);
        let n = u64::from_le_bytes(buf);
        let b = buf[0];
        let text = match code {
            "_p" | "_c" | "_u" => {
                let value = if code == "_p" {
                    if (32..127).contains(&b) {
                        (b as char).to_string()
                    } else {
                        ".".into()
                    }
                } else if code == "_u" && b < 32 {
                    "nul soh stx etx eot enq ack bel bs ht lf vt ff cr so si dle dc1 dc2 dc3 dc4 nak syn etb can em sub esc fs gs rs us".split_whitespace().nth(b as usize).unwrap().into()
                } else if code == "_u" && b == 127 {
                    "del".into()
                } else {
                    match b {
                        0 => "\\0".into(),
                        7 => "\\a".into(),
                        8 => "\\b".into(),
                        9 => "\\t".into(),
                        10 => "\\n".into(),
                        11 => "\\v".into(),
                        12 => "\\f".into(),
                        13 => "\\r".into(),
                        32..=126 => (b as char).to_string(),
                        _ => format!("{b:03o}"),
                    }
                };
                format!("{value:>width$}", width = self.width)
            }
            _ => {
                let value = match code {
                    "d" | "i" => {
                        let shift = 64 - self.bytes * 8;
                        (((n << shift) as i64) >> shift).to_string()
                    }
                    "g" | "G" | "e" | "E" | "f" => match self.bytes {
                        4 => f64::from(f32::from_bits(n as u32)).to_string(),
                        8 => f64::from_bits(n).to_string(),
                        _ => return Err(bad()),
                    },
                    _ if self.bytes == 0 => addr.to_string(),
                    _ => n.to_string(),
                };
                bu_fmt::number(
                    &format!("{}{}", self.spec, code.chars().last().unwrap()),
                    &value,
                )
                .ok_or_else(bad)?
            }
        };
        out.write_all(text.as_bytes())
    }
}
