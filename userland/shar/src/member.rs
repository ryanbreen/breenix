//! One file of an archive: how it is stored, and the lines that carry it.
use std::{io, ops::Range, os::unix::fs::MetadataExt};

/// How the archive's text is made from a file's contents.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum Encoding {
    /// Uuencode what is not text.
    #[default]
    Mixed,
    Binary,
    Text,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compactor {
    Gzip,
    Bzip2,
    Xz,
}

impl Compactor {
    pub const ALL: [Self; 3] = [Self::Gzip, Self::Bzip2, Self::Xz];

    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Bzip2 => "bzip2",
            Self::Xz => "xz",
        }
    }

    /// The reference's word for a file so stored.
    pub fn stored(self) -> &'static str {
        match self {
            Self::Gzip => "gzipped",
            Self::Bzip2 => "bzipped",
            Self::Xz => "xz-compressed",
        }
    }

    fn pack(self, data: &[u8], level: u8) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Self::Gzip => {
                let format = bu_flate::Format::Gzip;
                bu_flate::encode(&mut &data[..], &mut out, format, level, None, 0)?;
            }
            Self::Bzip2 => bu_bzip2::encode(data, &mut out, level)?,
            Self::Xz => {
                let options = bu_xz::Options {
                    format: bu_xz::Format::Xz,
                    level,
                    ..Default::default()
                };
                bu_xz::encode(data, &mut out, options)?;
            }
        }
        Ok(out)
    }
}

/// What the options before a file say about it.
#[derive(Clone, Copy)]
pub struct Storage {
    pub encoding: Encoding,
    pub compactor: Option<Compactor>,
    pub level: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Form {
    Empty,
    Text,
    Binary,
    Packed(Compactor),
}

pub struct Member {
    /// The name in the archive.
    pub name: Vec<u8>,
    pub mode: u32,
    pub mtime: i64,
    pub size: u64,
    pub md5: String,
    pub form: Form,
    /// The here-document that ends the lines.
    pub delimiter: Vec<u8>,
    text: Vec<u8>,
    lines: Vec<Range<usize>>,
}

/// shar(1), --mixed-uuencode. A here-document adds the last newline, and a
/// shell drops NUL characters, so `carried` is what any text must meet.
fn carried(data: &[u8]) -> bool {
    data.ends_with(b"\n") && !data.contains(&0)
}

fn mailable(data: &[u8]) -> bool {
    carried(data)
        && data
            .iter()
            .all(|&b| matches!(b, b'\x08' | b'\t' | b'\n' | b'\x0c' | b' '..=b'~'))
        && data
            .split(|&b| b == b'\n')
            .all(|line| line.len() <= 200 && !from_line(line))
}

/// Mail programs change a line that starts so.
fn from_line(line: &[u8]) -> bool {
    line.get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case(b"from "))
}

/// Lines that mail programs or unshar's --exit-0 would take for their own.
fn needs_prefix(line: &[u8]) -> bool {
    matches!(line.first(), Some(b'X' | b'.' | b'~' | b'-'))
        || from_line(line)
        || line.starts_with(b"exit")
}

pub struct Shape<'a> {
    pub delimiter: &'a [u8],
    /// Put the prefix on every line.
    pub prefix: bool,
}

impl Member {
    pub fn new(
        name: Vec<u8>,
        meta: &std::fs::Metadata,
        data: &[u8],
        storage: Storage,
        shape: &Shape,
    ) -> io::Result<Self> {
        let form = match (storage.compactor, storage.encoding) {
            _ if data.is_empty() => Form::Empty,
            (Some(compactor), _) => Form::Packed(compactor),
            (None, Encoding::Text) if carried(data) => Form::Text,
            (None, Encoding::Mixed) if mailable(data) => Form::Text,
            _ => Form::Binary,
        };
        let mode = meta.mode() & 0o777;
        let encoded;
        let body = match form {
            Form::Empty | Form::Text => data,
            Form::Binary | Form::Packed(_) => {
                let packed;
                let input = if let Form::Packed(compactor) = form {
                    packed = compactor.pack(data, storage.level)?;
                    &packed[..]
                } else {
                    data
                };
                let mut out = Vec::new();
                uuencode::encode(input, &mut out, mode, "file".as_ref(), false, false)?;
                encoded = out;
                &encoded[..]
            }
        };
        let mut text = Vec::with_capacity(body.len() + body.len() / 32);
        let mut lines = Vec::new();
        for line in body.split_inclusive(|&b| b == b'\n') {
            let start = text.len();
            let content = line.strip_suffix(b"\n").unwrap_or(line);
            if shape.prefix || needs_prefix(content) || content == shape.delimiter {
                text.push(b'X');
            }
            text.extend_from_slice(line);
            lines.push(start..text.len());
        }
        let mut delimiter = shape.delimiter.to_vec();
        while lines
            .iter()
            .any(|l| text[l.start..l.end - 1] == delimiter[..])
        {
            delimiter.push(b'_');
        }
        let mut digest = bu_hash::new("md5", None).expect("MD5 is a known digest");
        digest.update(data);
        Ok(Self {
            name,
            mode,
            mtime: meta.mtime(),
            size: data.len() as u64,
            md5: digest.finish().iter().map(|b| format!("{b:02x}")).collect(),
            form,
            delimiter,
            text,
            lines,
        })
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The bytes in the longest line, with its newline.
    pub fn longest_line(&self) -> usize {
        self.lines
            .iter()
            .map(ExactSizeIterator::len)
            .max()
            .unwrap_or(0)
    }

    /// The text of the lines from `from` up to `to`.
    pub fn lines(&self, from: usize, to: usize) -> &[u8] {
        match self.lines.get(from..to) {
            Some([first, .., last]) => &self.text[first.start..last.end],
            Some([only]) => &self.text[only.clone()],
            _ => &[],
        }
    }

    /// The end of the longest run of lines from `from` that fits in `room`
    /// bytes. It has one line at least, so that a split always advances. The
    /// caller sees to it that the longest line fits.
    pub fn fit(&self, from: usize, room: usize) -> usize {
        let start = self.lines[from].start;
        let more = self.lines[from + 1..]
            .iter()
            .take_while(|line| line.end - start <= room)
            .count();
        from + 1 + more
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_what_mail_leaves_alone() {
        let long = [&[b'a'; 200][..], b"\n"].concat();
        for data in [
            &b"hello\n"[..],
            b"a\x08b\tc\x0cd\n",
            b"from\n",
            b"xfrom x\n",
            &long,
        ] {
            assert!(mailable(data));
        }
        let longer = [&[b'a'; 201][..], b"\n"].concat();
        for data in [
            &b"no newline"[..],
            b"\0\n",
            b"a\rb\n",
            b"a\x1bb\n",
            b"\x7f\n",
            "é\n".as_bytes(),
            b"x\nFrom me\n",
            b"fRoM me\n",
            &longer,
        ] {
            assert!(!mailable(data));
        }
        assert!(carried("é\r\n".as_bytes()));
        assert!(!carried(b"a"));
        assert!(!carried(b"a\0\n"));
    }

    fn member(data: &[u8], delimiter: &str, prefix: bool) -> Member {
        let storage = Storage {
            encoding: Encoding::Text,
            compactor: None,
            level: 9,
        };
        let shape = Shape {
            delimiter: delimiter.as_bytes(),
            prefix,
        };
        let meta = std::fs::metadata(".").unwrap();
        Member::new(b"f".to_vec(), &meta, data, storage, &shape).unwrap()
    }

    #[test]
    fn a_line_never_ends_its_own_document() {
        let m = member(b"END\nXEND\nexit 0\n.\nplain\n", "END", false);
        assert_eq!(m.lines(0, 5), b"XEND\nXXEND\nXexit 0\nX.\nplain\n");
        assert_eq!(m.delimiter, b"END");
        // With a prefix, the delimiter itself can be a line.
        let m = member(b"END\nEND_\n", "XEND", true);
        assert_eq!(m.lines(0, 2), b"XEND\nXEND_\n");
        assert_eq!(m.delimiter, b"XEND__");
    }

    #[test]
    fn a_run_of_lines_fits_the_room() {
        let m = member(b"aa\nbb\ncc\n", "END", false);
        assert_eq!(
            (m.fit(0, 0), m.fit(0, 5), m.fit(0, 6), m.fit(1, 99)),
            (1, 1, 2, 3)
        );
    }
}
