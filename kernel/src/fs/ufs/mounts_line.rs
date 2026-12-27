use alloc::{collections::TryReserveError, vec::Vec};

/// Append a daemon's mount to `out`, or leave `out` as it was.
pub fn push_mount_line(out: &mut Vec<u8>, source: &[u8], dir: &[u8], options: &str) -> Result<(), TryReserveError> {
    fn append_field(out: &mut Vec<u8>, field: &[u8]) {
        for &byte in field {
            match byte {
                b' ' => out.extend_from_slice(b"\\040"),
                b'\t' => out.extend_from_slice(b"\\011"),
                b'\n' => out.extend_from_slice(b"\\012"),
                b'\\' => out.extend_from_slice(b"\\134"),
                _ => out.push(byte),
            }
        }
    }
    // An escaped byte takes four.
    out.try_reserve(4 * (source.len() + dir.len()) + options.len() + 16)?;
    append_field(out, source);
    out.push(b' ');
    append_field(out, dir);
    out.extend_from_slice(b" ufs ");
    out.extend_from_slice(options.as_bytes());
    out.extend_from_slice(b" 0 0\n");
    Ok(())
}
