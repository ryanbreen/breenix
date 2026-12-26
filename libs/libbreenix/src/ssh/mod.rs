//! What a machine keeps for SSH: its host key, its accounts' authorized keys, and
//! the store that carries both from one installed root to the next. The protocol
//! itself is in Wonderland's ssh and sshd.

pub mod account;
pub mod host_keys;
pub mod keys;
pub mod machine_state;

/// SSH string encoding helpers (RFC 4251 §5)
pub struct SshBuf;

impl SshBuf {
    /// Encode a u32 in big-endian (network byte order).
    pub fn put_u32(buf: &mut Vec<u8>, val: u32) {
        buf.extend_from_slice(&val.to_be_bytes());
    }

    /// Encode a byte string with a uint32 length prefix.
    pub fn put_string(buf: &mut Vec<u8>, data: &[u8]) {
        Self::put_u32(buf, data.len() as u32);
        buf.extend_from_slice(data);
    }

    /// Read a u32 from a byte slice, advancing the position.
    pub fn get_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
        if *pos + 4 > data.len() {
            return None;
        }
        let val = u32::from_be_bytes([
            data[*pos],
            data[*pos + 1],
            data[*pos + 2],
            data[*pos + 3],
        ]);
        *pos += 4;
        Some(val)
    }

    /// Read an SSH string from a byte slice, advancing the position.
    pub fn get_string<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
        let len = Self::get_u32(data, pos)? as usize;
        if *pos + len > data.len() {
            return None;
        }
        let result = &data[*pos..*pos + len];
        *pos += len;
        Some(result)
    }
}
