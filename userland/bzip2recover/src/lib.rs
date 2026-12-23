//! bzip2recover, from bzip2(1), RECOVERING DATA FROM DAMAGED FILES: find the
//! blocks of a damaged file by their marks, and write each one out as a file
//! of its own.
//!
//! The format is Joe Tsai's "BZIP2: Format Specification": 2.2.2 for the
//! stream, and 2.2.3 and 2.2.4 for the marks, which start at any bit.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, BufReader, BufWriter, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
    },
    process::ExitCode,
};

const NAME: &str = "bzip2recover";
const HELP: &str = "\
Usage: bzip2recover FILE
Write each block of the damaged bzip2 file FILE to a file of its own.
Block 1 of file.bz2 goes to rec00001file.bz2 beside it, and so on. An
existing file is never replaced. Test the results with bzip2 -t.

      --help     show this help
      --version  show the version
";

const MARK_BITS: u64 = 48;
const MARK_MASK: u64 = (1 << MARK_BITS) - 1;
const BLOCK_MARK: u64 = 0x3141_5926_5359;
const END_MARK: u64 = 0x1772_4538_5090;
/// Shorter runs between two marks are not blocks: 1.0.8 passes over a run of
/// 130 bits and reports one of 131, and it names an unfinished block at the
/// end of the file from 39 bits.
const SHORTEST: u64 = 131;
const SHORTEST_CUT: u64 = 39;

fn say(parts: &[&[u8]]) {
    let _ = io::stderr().write_all(&[&parts.concat()[..], b"\n"].concat());
}

fn complain(parts: &[&[u8]]) {
    say(&[NAME.as_bytes(), b": ", &parts.concat()]);
}

struct Bits<R> {
    input: BufReader<R>,
    byte: u8,
    left: u32,
}
impl<R: Read> Bits<R> {
    fn new(input: R) -> Self {
        Self {
            input: BufReader::with_capacity(1 << 16, input),
            byte: 0,
            left: 0,
        }
    }
    fn next(&mut self) -> io::Result<Option<u8>> {
        if self.left == 0 {
            let mut byte = [0];
            if let Err(e) = self.input.read_exact(&mut byte) {
                return if e.kind() == io::ErrorKind::UnexpectedEof {
                    Ok(None)
                } else {
                    Err(e)
                };
            }
            (self.byte, self.left) = (byte[0], 8);
        }
        self.left -= 1;
        Ok(Some(self.byte >> self.left & 1))
    }
}

/// The first bit after a block's mark, and the bit after the block's last.
struct Block {
    start: u64,
    end: u64,
}

/// Find the blocks, and report each one as it ends.
fn scan(input: impl Read) -> io::Result<Vec<Block>> {
    let mut bits = Bits::new(input);
    let mut blocks = Vec::new();
    let mut window = 0;
    let mut read = 0;
    let mut marks = 0u64;
    let mut start = 0;
    while let Some(bit) = bits.next()? {
        window = (window << 1 | u64::from(bit)) & MARK_MASK;
        read += 1;
        if read < MARK_BITS || !matches!(window, BLOCK_MARK | END_MARK) {
            continue;
        }
        let end = read - MARK_BITS;
        if marks > 0 && end >= start + SHORTEST {
            blocks.push(Block { start, end });
            say(&[
                format!("   block {} runs from {start} to {}", blocks.len(), end - 1).as_bytes(),
            ]);
        }
        marks += 1;
        start = read;
    }
    if marks > 0 && read >= start + SHORTEST_CUT {
        say(&[format!("   block {marks} runs from {start} to {read} (incomplete)").as_bytes()]);
    }
    Ok(blocks)
}

/// Bits, high bit first, packed into bytes.
struct Packer<W: Write> {
    out: BufWriter<W>,
    byte: u8,
    used: u32,
}
impl<W: Write> Packer<W> {
    fn bit(&mut self, bit: u8) -> io::Result<()> {
        self.byte = self.byte << 1 | bit;
        self.used += 1;
        if self.used == 8 {
            self.out.write_all(&[self.byte])?;
            (self.byte, self.used) = (0, 0);
        }
        Ok(())
    }
    fn bits(&mut self, value: u64, count: u64) -> io::Result<()> {
        (0..count)
            .rev()
            .try_for_each(|i| self.bit((value >> i & 1) as u8))
    }
    fn finish(mut self) -> io::Result<()> {
        while self.used != 0 {
            self.bit(0)?;
        }
        self.out.flush()
    }
}

enum Fault {
    Read(io::Error),
    Write(io::Error),
}

/// A stream with one block. Its checksum is the block's own, which is the
/// first 32 bits after the mark.
fn copy(bits: &mut Bits<impl Read>, size: u64, out: impl Write) -> Result<(), Fault> {
    let mut packer = Packer {
        out: BufWriter::new(out),
        byte: 0,
        used: 0,
    };
    let magic = u64::from(u32::from_be_bytes(*b"BZh9"));
    packer.bits(magic, 32).map_err(Fault::Write)?;
    packer.bits(BLOCK_MARK, MARK_BITS).map_err(Fault::Write)?;
    let mut sum = 0;
    for i in 0..size {
        let bit = bits.next().and_then(cut).map_err(Fault::Read)?;
        if i < 32 {
            sum = sum << 1 | u64::from(bit);
        }
        packer.bit(bit).map_err(Fault::Write)?;
    }
    packer
        .bits(END_MARK, MARK_BITS)
        .and_then(|()| packer.bits(sum, 32))
        .and_then(|()| packer.finish())
        .map_err(Fault::Write)
}

/// The scan reached this bit, so a file without it has become shorter.
fn cut(bit: Option<u8>) -> io::Result<u8> {
    bit.ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

/// rec00001NAME.bz2, in the directory of the damaged file.
fn target(file: &OsStr, number: usize) -> OsString {
    let bytes = file.as_bytes();
    let base = bytes.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let mut name = bytes[..base].to_vec();
    name.extend(format!("rec{number:05}").as_bytes());
    name.extend(&bytes[base..]);
    if !name.ends_with(b".bz2") {
        name.extend(b".bz2");
    }
    OsString::from_vec(name)
}

fn failed(action: &str, name: &OsStr, e: &io::Error) {
    complain(&[
        b"I/O error ",
        action.as_bytes(),
        b" \x60",
        name.as_bytes(),
        b"', possible reason follows.",
    ]);
    complain(&[bu_diag::file_error(e).as_bytes()]);
    complain(&[b"warning: output file(s) may be incomplete."]);
}

fn recover(file: &OsStr) -> Result<(), ()> {
    let open =
        || File::open(file).map_err(|_| complain(&[b"can't read \x60", file.as_bytes(), b"'"]));
    let input = open()?;
    complain(&[b"searching for block boundaries ..."]);
    let blocks = scan(input).map_err(|e| failed("reading", file, &e))?;
    if blocks.is_empty() {
        complain(&[b"sorry, I couldn't find any block boundaries."]);
        return Err(());
    }
    complain(&[b"splitting into blocks"]);
    let mut bits = Bits::new(open()?);
    let mut read = 0;
    for (i, block) in blocks.iter().enumerate() {
        while read < block.start {
            bits.next()
                .and_then(cut)
                .map_err(|e| failed("reading", file, &e))?;
            read += 1;
        }
        let name = target(file, i + 1);
        let number = (i + 1).to_string();
        say(&[
            b"   writing block ",
            number.as_bytes(),
            b" to \x60",
            name.as_bytes(),
            b"' ...",
        ]);
        // The damaged file's owner alone can read a block (mode 0600), and
        // an existing file is kept.
        let out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&name)
            .map_err(|_| complain(&[b"can't write \x60", name.as_bytes(), b"'"]))?;
        copy(&mut bits, block.end - block.start, out).map_err(|fault| match fault {
            Fault::Read(e) => failed("reading", file, &e),
            Fault::Write(e) => failed("writing", &name, &e),
        })?;
        read = block.end;
    }
    complain(&[b"finished"]);
    Ok(())
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let diag = bu_diag::Diagnostics(NAME);
    if let [option] = &args[..] {
        // 1.0.8 has no options and reads a file by these names. Name such a
        // file with ./ before it.
        if option == "--help" {
            return diag.help(HELP, 0);
        }
        if option == "--version" {
            return diag.version(env!("CARGO_PKG_VERSION"), 0);
        }
    }
    // The first line names the release whose messages these are.
    say(&[b"bzip2recover 1.0.8: extracts blocks from damaged .bz2 files."]);
    let [file] = &args[..] else {
        complain(&[b"usage is \x60bzip2recover damaged_file_name'."]);
        say(&[b"\trestrictions on size of recovered file: None"]);
        return ExitCode::FAILURE;
    };
    match recover(file) {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests;
