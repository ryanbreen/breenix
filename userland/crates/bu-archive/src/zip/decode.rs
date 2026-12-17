//! APPNOTE §§4.4.4–5 and 5.8. Each decoder sees only its member.
//! Check output before handing each chunk to the destination.
use super::*;
use std::io::{BufReader, SeekFrom};

struct Checked<W> {
    out: W,
    left: u64,
    crc: u32,
}
impl<W: Write> Write for Checked<W> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        if data.len() as u64 > self.left {
            return Err(bad("ZIP output exceeds declared size"));
        }
        let n = self.out.write(data)?;
        self.crc = bu_crc::crc32(self.crc, &data[..n]);
        self.left -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> Result<()> {
        self.out.flush()
    }
}

impl Member {
    pub(super) fn decode(
        &self,
        r: &mut (impl Read + Seek),
        out: impl Write,
        work: &mut Work,
    ) -> Result<()> {
        r.seek(SeekFrom::Start(self.offset))?;
        let mut input = r.take(self.compressed);
        let mut dest = Checked {
            out,
            left: self.size,
            crc: 0,
        };
        match self.method {
            0 => {
                work.charge(self.size)?;
                io::copy(&mut input, &mut dest)?;
            }
            8 => {
                let mut stream = BufReader::new(&mut input);
                let mut meter = bu_flate::Work::limited(work.left());
                let result =
                    bu_flate::decode(&mut stream, &mut dest, bu_flate::Format::Raw, &mut meter);
                work.charge(meter.steps)?;
                result?;
                if !stream.buffer().is_empty() {
                    return Err(bad("incorrect compressed size"));
                }
            }
            12 => {
                use bu_bzip2::DecodeError;
                let mut meter = bu_bzip2::Meter::limited(work.left());
                let result = bu_bzip2::decode(&mut input, &mut dest, &mut meter);
                work.charge(meter.steps)?;
                match result {
                    Ok(false) => (),
                    Ok(true) => return Err(bad("incorrect compressed size")),
                    Err(DecodeError::Io(e)) => return Err(e),
                    Err(DecodeError::Randomised) => {
                        return Err(bad("randomised bzip2 block is not supported"))
                    }
                    Err(_) => return Err(bad("invalid bzip2 data")),
                }
            }
            14 | 95 => {
                let mut prefix = Vec::new();
                let format = if self.method == 14 {
                    // §5.8.8. Forward the five properties as an LZMA-alone
                    // header. Bit 1 promises EOS, otherwise supply the size
                    // (Pavlov, LZMA specification, "lzma file format").
                    let mut h = [0; 9];
                    input.read_exact(&mut h)?;
                    if h[2..4] != [5, 0] {
                        return Err(bad("invalid ZIP LZMA properties"));
                    }
                    prefix.extend_from_slice(&h[4..]);
                    let len = if self.flags & 2 != 0 {
                        u64::MAX
                    } else {
                        self.size
                    };
                    prefix.extend_from_slice(&len.to_le_bytes());
                    bu_xz::Format::Lzma
                } else {
                    bu_xz::Format::Xz
                };
                // Local decoder budget, including a 64 MiB preset dictionary.
                let options = bu_xz::Options {
                    format,
                    memory: 72 * bu_xz::MIB,
                    ..Default::default()
                };
                let mut meter = bu_xz::Meter::new(work.left());
                let result = bu_xz::decode(
                    prefix.as_slice().chain(&mut input),
                    &mut dest,
                    options,
                    &mut meter,
                );
                work.charge(meter.steps)?;
                result?;
            }
            _ => return Err(bad("invalid ZIP method")),
        }
        if input.limit() != 0 || dest.left != 0 {
            return Err(bad("incorrect ZIP member size"));
        }
        if dest.crc != self.crc {
            return Err(bad("ZIP CRC mismatch"));
        }
        Ok(())
    }
}
