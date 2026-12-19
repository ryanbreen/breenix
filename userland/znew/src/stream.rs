//! Decode on one thread and hand the plain bytes to the caller through a
//! bounded queue, so memory does not grow with the size of the data.
use bu_flate::{Format, Work};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    sync::mpsc::{sync_channel, Receiver, SyncSender},
};

const CHUNK: usize = 64 * 1024;
const QUEUE: usize = 4;

struct Sender(SyncSender<Vec<u8>>);
impl Write for Sender {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .send(bytes.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Plain {
    queue: Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    used: usize,
}
impl BufRead for Plain {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.used == self.chunk.len() {
            // The decoder drops its end after the last chunk or an error.
            self.chunk = self.queue.recv().unwrap_or_default();
            self.used = 0;
        }
        Ok(&self.chunk[self.used..])
    }
    fn consume(&mut self, count: usize) {
        self.used += count;
    }
}
impl Read for Plain {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.fill_buf()?.read(out)?;
        self.consume(count);
        Ok(count)
    }
}

fn decode(source: &File, out: Sender) -> io::Result<()> {
    let mut input = BufReader::with_capacity(CHUNK, source);
    input.rewind()?;
    let mut out = BufWriter::with_capacity(CHUNK, out);
    if input.fill_buf()?.starts_with(&[31, 157]) {
        bu_lzw::decode(&mut input, &mut out, |_| Ok(()))?;
    } else if bu_flate::decode(&mut input, &mut out, Format::Gzip, &mut Work::default())?.trailing {
        return Err(io::Error::other("trailing data"));
    }
    out.flush()
}

/// Give `consume` the decoded bytes of a .Z or gzip file. A corrupt source
/// ends the bytes early, so its error replaces whatever `consume` returned.
pub fn plain<T>(source: &File, consume: impl FnOnce(&mut Plain) -> io::Result<T>) -> io::Result<T> {
    let (sender, queue) = sync_channel(QUEUE);
    std::thread::scope(|scope| {
        let decoder = scope.spawn(move || decode(source, Sender(sender)));
        let mut reader = Plain {
            queue,
            chunk: Vec::new(),
            used: 0,
        };
        let result = consume(&mut reader);
        // Closing the queue stops a decoder whose reader failed.
        drop(reader);
        let decoded = decoder
            .join()
            .map_err(|_| io::Error::other("decoder failed"))?;
        match decoded {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe || result.is_ok() => Err(e),
            _ => result,
        }
    })
}

/// Compares what is written to it with the remaining bytes of a reader.
struct Matcher<'a, R>(&'a mut R);
impl<R: BufRead> Write for Matcher<'_, R> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let expected = self.0.fill_buf()?;
        let count = expected.len().min(bytes.len());
        if count == 0 && !bytes.is_empty() || expected[..count] != bytes[..count] {
            return Err(io::Error::other("verification failed"));
        }
        self.0.consume(count);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decode a gzip stream and require exactly the bytes of `expected`.
pub fn verify(gzip: &mut impl BufRead, expected: &mut impl BufRead) -> io::Result<()> {
    let mut out = Matcher(&mut *expected);
    bu_flate::decode(gzip, &mut out, Format::Gzip, &mut Work::default())?;
    if expected.fill_buf()?.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other("verification failed"))
    }
}

#[test]
fn verification_requires_the_same_bytes_and_length() {
    let mut gzip = Vec::new();
    bu_flate::encode(
        &mut b"plain bytes".as_slice(),
        &mut gzip,
        Format::Gzip,
        6,
        None,
        0,
    )
    .unwrap();
    let check = |expected: &[u8]| {
        // A short buffer splits the comparison at different places.
        let mut expected = BufReader::with_capacity(4, expected);
        verify(&mut gzip.as_slice(), &mut expected).is_ok()
    };
    assert!(check(b"plain bytes"));
    for wrong in ["plain byte", "plain bytes!", "plain_bytes", ""] {
        assert!(!check(wrong.as_bytes()), "{wrong}");
    }
}
