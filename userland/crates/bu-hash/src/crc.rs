//! POSIX cksum and reflected IEEE CRC-32 use opposite bit orders.
const fn table(reflected: bool) -> [u32; 256] {
    let mut entries = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = (i as u32) << 24;
        if reflected {
            x = ((i as u8).reverse_bits() as u32) << 24;
        }
        let mut bit = 0;
        while bit < 8 {
            x = if x >> 31 == 0 {
                x << 1
            } else {
                (x << 1) ^ 0x04c11db7
            };
            bit += 1;
        }
        entries[i] = if reflected { x.reverse_bits() } else { x };
        i += 1;
    }
    entries
}

static FORWARD: [u32; 256] = table(false);
static REVERSE: [u32; 256] = table(true);

pub(super) struct Crc {
    value: u32,
    length: Option<u64>,
}

impl Crc {
    pub(super) fn posix() -> Self {
        Self {
            value: 0,
            length: Some(0),
        }
    }
    pub(super) fn reflected() -> Self {
        Self {
            value: u32::MAX,
            length: None,
        }
    }
}

fn forward(value: u32, byte: u8) -> u32 {
    (value << 8) ^ FORWARD[((value >> 24) as u8 ^ byte) as usize]
}

impl crate::Digest for Crc {
    fn update(&mut self, data: &[u8]) {
        if let Some(n) = &mut self.length {
            *n += data.len() as u64;
            self.value = data.iter().copied().fold(self.value, forward);
        } else {
            for &b in data {
                self.value = (self.value >> 8) ^ REVERSE[(self.value as u8 ^ b) as usize];
            }
        }
    }
    fn finish(self: Box<Self>) -> Vec<u8> {
        let mut value = self.value;
        // POSIX uses the shortest little-endian byte count, empty for zero.
        let mut n = self.length.unwrap_or(0);
        while n != 0 {
            value = forward(value, n as u8);
            n >>= 8;
        }
        (!value).to_be_bytes().to_vec()
    }
}
