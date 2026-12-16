//! Unkeyed sequential BLAKE2b, RFC 7693 §§2–3.
use crate::sha::IV512;

const SIGMA: [[usize; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

fn mix(v: &mut [u64; 16], [a, b, c, d]: [usize; 4], x: u64, y: u64) {
    for (word, r, s) in [(x, 32, 24), (y, 16, 63)] {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(word);
        v[d] = (v[d] ^ v[a]).rotate_right(r);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(s);
    }
}

pub(super) struct Blake {
    h: [u64; 8],
    bytes: u128,
    block: [u8; 128],
    used: usize,
    output: usize,
}

impl Blake {
    pub(super) fn new(output: usize) -> Self {
        let mut h = IV512;
        h[0] ^= 0x01010000 | output as u64;
        Self {
            h,
            bytes: 0,
            block: [0; 128],
            used: 0,
            output,
        }
    }

    fn compress(&mut self, last: bool) {
        self.bytes += self.used as u128;
        let mut v = [0; 16];
        v[..8].copy_from_slice(&self.h);
        v[8..].copy_from_slice(&IV512);
        v[12] ^= self.bytes as u64;
        v[13] ^= (self.bytes >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        let mut m = [0; 16];
        for (word, bytes) in m.iter_mut().zip(self.block.chunks_exact(8)) {
            *word = u64::from_le_bytes(bytes.try_into().unwrap());
        }
        for s in SIGMA.iter().cycle().take(12) {
            for i in 0..4 {
                mix(
                    &mut v,
                    [i, i + 4, i + 8, i + 12],
                    m[s[2 * i]],
                    m[s[2 * i + 1]],
                );
            }
            for i in 0..4 {
                mix(
                    &mut v,
                    [i, 4 + (i + 1) % 4, 8 + (i + 2) % 4, 12 + (i + 3) % 4],
                    m[s[8 + 2 * i]],
                    m[s[9 + 2 * i]],
                );
            }
        }
        for i in 0..8 {
            self.h[i] ^= v[i] ^ v[i + 8];
        }
    }
}

impl crate::Digest for Blake {
    fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            // Keep even a full block until another byte proves it is nonfinal.
            if self.used == 128 {
                self.compress(false);
                self.used = 0;
            }
            let n = data.len().min(128 - self.used);
            self.block[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
        }
    }
    fn finish(mut self: Box<Self>) -> Vec<u8> {
        self.block[self.used..].fill(0);
        self.compress(true);
        self.h
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .take(self.output)
            .collect()
    }
}
