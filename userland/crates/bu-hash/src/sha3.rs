//! FIPS 202 §§3–6. Lanes use index x + 5*y and little-endian byte order.
pub(super) struct Sha3 {
    lanes: [u64; 25],
    rate: usize,
    used: usize,
}

impl Sha3 {
    pub(super) fn new(output: usize) -> Self {
        Self {
            lanes: [0; 25],
            rate: 200 - 2 * output,
            used: 0,
        }
    }
    fn xor(&mut self, offset: usize, byte: u8) {
        self.lanes[offset / 8] ^= (byte as u64) << (8 * (offset % 8));
    }
}

impl crate::Digest for Sha3 {
    fn update(&mut self, data: &[u8]) {
        for &byte in data {
            self.xor(self.used, byte);
            self.used += 1;
            if self.used == self.rate {
                permute(&mut self.lanes);
                self.used = 0;
            }
        }
    }
    fn finish(mut self: Box<Self>) -> Vec<u8> {
        // Domain bits 01 and pad10*1 can share the last byte.
        self.xor(self.used, 0x06);
        self.xor(self.rate - 1, 0x80);
        permute(&mut self.lanes);
        // Each fixed SHA-3 digest fits in one squeeze.
        self.lanes
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .take((200 - self.rate) / 2)
            .collect()
    }
}

fn permute(a: &mut [u64; 25]) {
    const RHO: [u32; 25] = [
        0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56,
        14,
    ];
    const RC: [u64; 24] = [
        0x0000000000000001,
        0x0000000000008082,
        0x800000000000808a,
        0x8000000080008000,
        0x000000000000808b,
        0x0000000080000001,
        0x8000000080008081,
        0x8000000000008009,
        0x000000000000008a,
        0x0000000000000088,
        0x0000000080008009,
        0x000000008000000a,
        0x000000008000808b,
        0x800000000000008b,
        0x8000000000008089,
        0x8000000000008003,
        0x8000000000008002,
        0x8000000000000080,
        0x000000000000800a,
        0x800000008000000a,
        0x8000000080008081,
        0x8000000000008080,
        0x0000000080000001,
        0x8000000080008008,
    ];
    for rc in RC {
        let parity: [u64; 5] =
            std::array::from_fn(|x| a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20]);
        let mut b = [0; 25];
        for x in 0..5 {
            let theta = parity[(x + 4) % 5] ^ parity[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                let i = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = (a[i] ^ theta).rotate_left(RHO[i]);
            }
        }
        for (row, src) in a.chunks_exact_mut(5).zip(b.chunks_exact(5)) {
            for x in 0..5 {
                row[x] = src[x] ^ (!src[(x + 1) % 5] & src[(x + 2) % 5]);
            }
        }
        a[0] ^= rc;
    }
}
