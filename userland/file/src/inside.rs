//! Expand the start of a compressed file, for -z and -Z.
use std::io::{self, Write};

/// Keeps the first bytes, and then fails to stop the decoder.
struct Start {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for Start {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = self.limit - self.bytes.len();
        if room == 0 && !data.is_empty() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let taken = data.len().min(room);
        self.bytes.extend(&data[..taken]);
        Ok(taken)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Gives the contents if these bytes are compressed. A damaged file still gives
/// the part before the damage, and it fails only without one.
pub fn unpack(head: &[u8], limit: usize) -> Option<Result<Vec<u8>, String>> {
    let mut out = Start {
        bytes: Vec::new(),
        limit,
    };
    let reason = |e: io::Error| match e.kind() {
        io::ErrorKind::UnexpectedEof => "File too short".to_owned(),
        _ => e.to_string(),
    };
    let (library, result) = match head {
        [0x1f, 0x8b, ..] => {
            let mut work = bu_flate::Work::default();
            let format = bu_flate::Format::Gzip;
            let result = bu_flate::decode(&mut &head[..], &mut out, format, &mut work);
            ("zlib", result.map(drop).map_err(reason))
        }
        [b'B', b'Z', b'h', ..] => {
            let result = bu_bzip2::decode(head, &mut out, &mut Default::default());
            let reason = |e| match e {
                bu_bzip2::DecodeError::Io(e) => reason(e),
                bu_bzip2::DecodeError::Truncated => "File too short".to_owned(),
                _ => "damaged data".to_owned(),
            };
            ("bzlib", result.map(drop).map_err(reason))
        }
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => {
            let options = bu_xz::Options {
                format: bu_xz::Format::Xz,
                memory: 128 * bu_xz::MIB,
                ..Default::default()
            };
            let result = bu_xz::decode(head, &mut out, options, &mut Default::default());
            ("xzlib", result.map_err(reason))
        }
        _ => return None,
    };
    Some(match result {
        Err(reason) if out.bytes.is_empty() => Err(format!("{library}: {reason}")),
        _ => Ok(out.bytes),
    })
}

#[test]
fn a_damaged_file_gives_the_part_before_the_damage() {
    let mut packed = Vec::new();
    let options = bu_xz::Options::default();
    bu_xz::encode(&b"words\n"[..], &mut packed, options).unwrap();
    assert_eq!(unpack(&packed, 3), Some(Ok(b"wor".to_vec())));
    assert_eq!(
        unpack(&packed[..8], 64),
        Some(Err("xzlib: Unexpected end of input".into()))
    );
    assert_eq!(unpack(b"words\n", 64), None);
}
