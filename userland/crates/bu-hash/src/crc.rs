//! POSIX cksum and reflected IEEE CRC-32 use opposite bit orders.
use bu_crc::{crc32, crc32_bzip2};

pub(super) struct Crc {
    value: u32,
    length: Option<u64>,
}

impl Crc {
    pub(super) fn posix() -> Self {
        // POSIX cksum starts the forward register at 0. bu-crc
        // accepts the complement of the register between updates.
        Self {
            value: u32::MAX,
            length: Some(0),
        }
    }

    pub(super) fn reflected() -> Self {
        Self {
            value: 0,
            length: None,
        }
    }
}

impl crate::Digest for Crc {
    fn update(&mut self, data: &[u8]) {
        self.value = if let Some(n) = &mut self.length {
            *n += data.len() as u64;
            crc32_bzip2(self.value, data)
        } else {
            crc32(self.value, data)
        };
    }

    fn finish(self: Box<Self>) -> Vec<u8> {
        let mut value = self.value;
        // POSIX uses the shortest little-endian byte count, empty for zero.
        let mut n = self.length.unwrap_or(0);
        while n != 0 {
            value = crc32_bzip2(value, &[n as u8]);
            n >>= 8;
        }
        value.to_be_bytes().to_vec()
    }
}
