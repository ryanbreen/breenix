//! Expand the start of a compressed file, for -z and -Z.
use std::{
    cell::Cell,
    io::{self, Write},
};

/// Keeps the first bytes of the first member, and then fails to stop the decoder.
struct Start<'a> {
    bytes: Vec<u8>,
    limit: usize,
    ended: &'a Cell<bool>,
}
impl Write for Start<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = self.limit - self.bytes.len();
        if self.ended.get() || room == 0 && !data.is_empty() {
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
/// the part before the damage, and it fails only without one. Later members can
/// hold something else, so only the first one counts, as in the reference.
pub fn unpack(head: &[u8], limit: usize) -> Option<Result<Vec<u8>, String>> {
    let ended = Cell::new(false);
    let mut out = Start {
        bytes: Vec::new(),
        limit,
        ended: &ended,
    };
    let reason = |e: io::Error| match e.kind() {
        io::ErrorKind::UnexpectedEof => "File too short".to_owned(),
        _ => e.to_string(),
    };
    let (library, result) = match head {
        [0x1f, 0x8b, ..] => {
            let mut work = bu_flate::Work::default();
            let result = bu_flate::decode_member(&mut &head[..], &mut out, &mut work);
            ("zlib", result.map(drop).map_err(reason))
        }
        [b'B', b'Z', b'h', ..] => {
            let mut meter = Default::default();
            // Only the end of a member has no block number.
            let seen = |block: Option<u64>, _, _| ended.set(ended.get() || block.is_none());
            let result = bu_bzip2::decode_observed(head, &mut out, &mut meter, false, seen);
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
                single: true,
                ..Default::default()
            };
            let result = bu_xz::decode(head, &mut out, options, &mut Default::default());
            ("xzlib", result.map_err(reason))
        }
        [b'P', b'K', 3, 4, ..] => {
            let mut work = bu_flate::Work::default();
            match bu_flate::unzip(&mut &head[..], &mut out, &mut work) {
                // Several files have no one answer, and some methods no decoder.
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    let reason = e.to_string();
                    let reason = reason.split(" -- ").next().unwrap_or_default();
                    return Some(Err(format!("zip: {reason}")));
                }
                result => ("zip", result.map(drop).map_err(reason)),
            }
        }
        [0x28, 0xb5, 0x2f, 0xfd, ..] => return Some(Err("zstd: not supported".to_owned())),
        _ => return None,
    };
    Some(match result {
        Err(reason) if out.bytes.is_empty() && !ended.get() => Err(format!("{library}: {reason}")),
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
