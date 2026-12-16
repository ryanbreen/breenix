//! Byte-oriented standard streams. Finish explicitly so a deferred I/O
//! error (including EPIPE) reaches the command before it chooses its status.
pub use bu_sys::{stderr, stdin};
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::AsFd;

/// Each dash borrows the same buffered stdin, including interleaved paste operands.
pub fn input(path: impl AsRef<std::path::Path>) -> io::Result<Box<dyn io::BufRead>> {
    let path = path.as_ref().as_os_str();
    if path == "-" {
        Ok(Box::new(stdin()?))
    } else {
        Ok(Box::new(io::BufReader::new(std::fs::File::open(path)?)))
    }
}

/// Write padding without the format machinery's 16-bit width limit.
pub fn pad(out: &mut impl Write, byte: u8, mut count: usize) -> io::Result<()> {
    let block = [byte; 256];
    while count != 0 {
        let n = count.min(block.len());
        out.write_all(&block[..n])?;
        count -= n;
    }
    Ok(())
}

pub fn buffered<W: Write>(
    sink: W,
    f: impl FnOnce(&mut BufWriter<W>) -> io::Result<()>,
) -> io::Result<()> {
    let mut output = BufWriter::new(sink);
    // Keep completed rows on input errors and preserve the original error.
    let result = f(&mut output).and(output.flush());
    // Never let Drop issue another write after a failed flush.
    let _ = output.into_parts();
    result
}

pub fn stdout(f: impl FnOnce(&mut BufWriter<bu_sys::Stdout>) -> io::Result<()>) -> io::Result<()> {
    // Serialize with std while keeping descriptor errors visible on fd 1.
    let _lock = io::stdout().lock();
    buffered(bu_sys::Stdout, f)
}

/// StdinLock is already buffered. Flush prompts before blocking on a tty.
pub fn copy_stdin(out: &mut impl Write) -> io::Result<()> {
    let mut input = stdin()?;
    let interactive = bu_sys::isatty(input.as_fd());
    let mut buf = [0; 8192];
    loop {
        if interactive {
            out.flush()?
        }
        match input.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => out.write_all(&buf[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

#[test]
fn byte_operand_opens_the_named_file() {
    use std::os::unix::ffi::OsStrExt;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let mut name = bu_bytes::ByteString::from(path.as_os_str());
    let mut data = Vec::new();
    input(&name).unwrap().read_to_end(&mut data).unwrap();
    assert_eq!(data, include_bytes!("../Cargo.toml"));
    name.extend_from_slice(b"\xff");
    assert!(input(&name).is_err());
    assert_eq!(name.as_os_str().as_bytes().last(), Some(&0xff));
}
