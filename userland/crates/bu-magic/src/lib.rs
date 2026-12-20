//! Identify a listed set of file formats by their published layouts. Each rule
//! names its specification. They are listed in docs/file-formats.md. Other input
//! is text or `data`.
#![forbid(unsafe_code)]
mod elf;
mod image;
mod macho;
mod pack;
mod pdf;
mod pe;
mod script;
mod text;

use std::io;

/// How much of an input the tests may look at.
#[derive(Clone, Debug)]
pub struct Limits {
    pub bytes: usize,
    pub encoding: usize,
    pub elf_notes: usize,
    pub elf_phnum: usize,
    pub elf_shnum: usize,
    pub elf_shsize: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: 7 << 20,
            encoding: 1 << 16,
            elf_notes: 256,
            elf_phnum: 2048,
            elf_shnum: 32768,
            elf_shsize: 128 << 20,
        }
    }
}

/// The groups of tests that a caller can turn off.
#[derive(Clone, Copy, Debug)]
pub struct Tests {
    pub formats: bool,
    pub elf_details: bool,
    pub tar: bool,
    pub text: bool,
    /// Without this, a script is named but its text is not described, and no
    /// character set is.
    pub encoding: bool,
}
impl Default for Tests {
    fn default() -> Self {
        Self {
            formats: true,
            elf_details: true,
            tar: true,
            text: true,
            encoding: true,
        }
    }
}

type ReadAt<'a> = dyn Fn(u64, &mut [u8]) -> io::Result<()> + 'a;

/// The start of a file, and a way to reach the rest when there is one.
pub struct Input<'a> {
    pub head: &'a [u8],
    /// The whole length, when it is known.
    pub size: Option<u64>,
    /// Fill the buffer from an offset. Streams have no such access.
    pub read_at: Option<&'a ReadAt<'a>>,
}
impl Input<'_> {
    /// Gives bytes only if the whole range is there and can be read.
    fn slice(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let end = offset.checked_add(len as u64)?;
        if end <= self.head.len() as u64 {
            return Some(self.head[offset as usize..end as usize].to_vec());
        }
        if self.size.is_none_or(|size| end > size) {
            return None;
        }
        let mut bytes = vec![0; len];
        (self.read_at?)(offset, &mut bytes).ok()?;
        Some(bytes)
    }
}

/// One thing that a file is. The description holds the file's own bytes, so
/// the caller escapes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub description: Vec<u8>,
    pub mime: &'static str,
    pub extensions: &'static str,
    /// The creator and type codes of classic Mac OS, or an empty string.
    pub apple: &'static str,
}
impl Match {
    fn new(description: impl Into<Vec<u8>>, mime: &'static str) -> Self {
        Self {
            description: description.into(),
            mime,
            extensions: "",
            apple: "",
        }
    }
    fn extensions(mut self, extensions: &'static str) -> Self {
        self.extensions = extensions;
        self
    }
    fn apple(mut self, apple: &'static str) -> Self {
        self.apple = apple;
        self
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// The best answer, then the others that also hold.
    pub matches: Vec<Match>,
    pub charset: &'static str,
    /// Only the text test recognized the input.
    pub plain_text: bool,
}

pub fn identify(input: &Input, tests: Tests, limits: &Limits) -> Report {
    let head = input.head;
    let text = text::classify(
        &head[..head.len().min(limits.encoding)],
        head.len() >= limits.bytes.min(limits.encoding),
    );
    let mut report = Report {
        matches: Vec::new(),
        charset: text
            .as_ref()
            .filter(|_| tests.encoding)
            .map_or("binary", |text| text.charset()),
        plain_text: false,
    };
    if head.is_empty() {
        report.matches = vec![Match::new("empty", "application/x-empty")];
        return report;
    }
    let data = Match::new("data", "application/octet-stream");
    if head.len() == 1 {
        report.charset = "binary";
        report.matches = vec![Match::new("very short file (no magic)", data.mime)];
        return report;
    }
    if tests.tar {
        report.matches.extend(pack::tar(head));
    }
    if tests.formats {
        if report.matches.is_empty() {
            report.matches.extend(pack::tar_magic(head));
        }
        // Only the parts of an ELF file, which have their own limits, and the
        // size at the end of a gzip file are read from beyond the head.
        let start = &Input {
            read_at: None,
            ..*input
        };
        // Signatures come first. A COFF object lacks one, so it is tried last.
        report.matches.extend(
            elf::identify(input, tests.elf_details, limits)
                .or_else(|| macho::identify(start))
                .or_else(|| image::png(head))
                .or_else(|| image::jpeg(head))
                .or_else(|| image::gif(head))
                .or_else(|| pdf::identify(head))
                .or_else(|| pack::zip(start))
                .or_else(|| pack::gzip(input))
                .or_else(|| pack::bzip2(head))
                .or_else(|| pack::xz(head))
                .or_else(|| pack::zstd(head))
                .or_else(|| pack::cpio(head))
                .or_else(|| pe::image(start))
                .or_else(|| pe::object(start)),
        );
    }
    if tests.text {
        if tests.formats && report.matches.is_empty() {
            let text = text.as_ref().filter(|_| tests.encoding);
            report.matches.extend(script::identify(head, text));
        }
        if let Some(text) = text.filter(|_| report.matches.is_empty()) {
            report.plain_text = true;
            report.matches = vec![Match::new(text.describe(false), "text/plain")];
            return report;
        }
    }
    // A format with a signature is also data, or it is the text it is made of.
    if report.matches.len() < 2 {
        report.matches.push(data);
    }
    report
}

// Integers at fixed offsets. A field has to end within the bytes.
fn field<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}
fn le16(bytes: &[u8], offset: usize) -> Option<u16> {
    field(bytes, offset).map(u16::from_le_bytes)
}
fn le32(bytes: &[u8], offset: usize) -> Option<u32> {
    field(bytes, offset).map(u32::from_le_bytes)
}
fn be16(bytes: &[u8], offset: usize) -> Option<u16> {
    field(bytes, offset).map(u16::from_be_bytes)
}
fn be32(bytes: &[u8], offset: usize) -> Option<u32> {
    field(bytes, offset).map(u32::from_be_bytes)
}

/// Unix time in UTC, as in `Sun Sep 13 12:26:40 2020`.
fn date(seconds: u32) -> String {
    bu_time::Timestamp::new(seconds.into(), 0)
        .and_then(|time| bu_time::Zone::utc().format(time, "%a %b %e %H:%M:%S %Y"))
        .expect("a 32-bit time is within the calendar")
}
