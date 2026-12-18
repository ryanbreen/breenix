//! Unix compress (.Z) reader. Welch, IEEE Computer 17(6), 1984.
//! The compress(1) width and block flags are observed on ncompress 5.0-3
//! (uncompress/suite/inputs/bits9, bits12, bits16, and clear).
#![forbid(unsafe_code)]
use std::io::{self, Read, Write};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "corrupt input.")
}

/// Decode one stream, returning the number of CLEARs. Charge each code and
/// each prefix link. At most 2^16 prefix/suffix pairs and one phrase live.
pub fn decode(
    input: &mut impl Read,
    output: &mut impl Write,
    mut charge: impl FnMut(u64) -> io::Result<()>,
) -> io::Result<u64> {
    let mut header = [0; 3];
    input.read_exact(&mut header)?;
    let max = header[2] & 31;
    if max > 16 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("compressed with {max} bits, can only handle 16 bits"),
        ));
    }
    if header[..2] != [0x1f, 0x9d] || !(9..=16).contains(&max) || header[2] & 0x60 != 0 {
        return Err(invalid());
    }
    let block = header[2] & 0x80 != 0;
    let first = 256 + usize::from(block);
    let capacity = 1usize << max;
    let mut dictionary = vec![(0u16, 0u8); capacity];
    let mut phrase = Vec::with_capacity(capacity);
    let mut next = first;
    let mut previous = None;
    let mut width = 9;
    let mut clears = 0;
    // bits12 and bits16 start each new width on a group boundary.
    // clear.in also discards the unused slots of the old eight-code
    // group on CLEAR. A group of eight w-bit codes occupies w bytes.
    let mut group = [0u8; 16];
    loop {
        let mut used = 0;
        while used < width {
            match input.read(&mut group[used..width]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if used == 0 {
            return Ok(clears);
        }
        if used < 2 {
            return Err(invalid());
        }
        for slot in 0..used * 8 / width {
            charge(1)?;
            let bit = slot * width;
            let offset = bit / 8;
            let mut packed = 0;
            for (i, &byte) in group[offset..used].iter().take(3).enumerate() {
                packed |= usize::from(byte) << (8 * i);
            }
            let code = (packed >> (bit % 8)) & ((1 << width) - 1);
            if block && code == 256 {
                clears += 1;
                next = first;
                previous = None;
                width = 9;
                break;
            }
            if code > next || (previous.is_none() && code >= 256) {
                return Err(invalid());
            }
            // Welch's missing-code case is the previous phrase with its
            // first character appended. Prefix links point to older codes.
            let mut index = if code == next {
                previous.ok_or_else(invalid)?
            } else {
                code
            };
            phrase.clear();
            while index >= 256 {
                charge(1)?;
                let (parent, tail) = dictionary[index];
                phrase.push(tail);
                index = usize::from(parent);
            }
            let head = index as u8;
            phrase.push(head);
            phrase.reverse();
            if code == next {
                phrase.push(head)
            }
            output.write_all(&phrase)?;
            if let Some(p) = previous {
                if next < capacity {
                    dictionary[next] = (p as u16, head);
                    next += 1;
                }
            }
            previous = Some(code);
            if next == 1 << width && next < capacity {
                width += 1;
                break;
            }
        }
    }
}
