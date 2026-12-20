//! FIPS 180-4 §§5–6. SHA-224 and SHA-384 use distinct initial states
//! with the SHA-256 and SHA-512 compression functions respectively.
mod sha256;
mod sha512;

pub(super) const IV512: [u64; 8] = sha512::H_INIT;

enum State {
    One([u32; 5]),
    Narrow([u32; 8]),
    Wide([u64; 8]),
}

pub(super) struct Sha {
    state: State,
    bytes: u128,
    block: [u8; 128],
    output: usize,
}

impl Drop for Sha {
    fn drop(&mut self) {
        bu_sys::wipe(&mut self.block);
        match &mut self.state {
            State::One(h) => bu_sys::wipe(h),
            State::Narrow(h) => bu_sys::wipe(h),
            State::Wide(h) => bu_sys::wipe(h),
        }
        bu_sys::wipe(std::slice::from_mut(&mut self.bytes));
    }
}

impl Sha {
    pub(super) fn new(bits: usize) -> Self {
        let state = match bits {
            160 => State::One([0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0]),
            224 => State::Narrow([
                0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939, 0xffc00b31, 0x68581511, 0x64f98fa7,
                0xbefa4fa4,
            ]),
            256 => State::Narrow(sha256::H_INIT),
            384 => State::Wide([
                0xcbbb9d5dc1059ed8,
                0x629a292a367cd507,
                0x9159015a3070dd17,
                0x152fecd8f70e5939,
                0x67332667ffc00b31,
                0x8eb44a8768581511,
                0xdb0c2e0d64f98fa7,
                0x47b5481dbefa4fa4,
            ]),
            512 => State::Wide(IV512),
            _ => unreachable!(),
        };
        Self {
            state,
            bytes: 0,
            block: [0; 128],
            output: bits / 8,
        }
    }

    /// SHA-512/256. Section 5.3.6 derives its initial state by hashing the
    /// name with SHA-512 from a modified state.
    pub(super) fn truncated() -> Self {
        let mut seed = Box::new(Self::new(512));
        seed.state = State::Wide(IV512.map(|word| word ^ 0xa5a5a5a5a5a5a5a5));
        crate::Digest::update(&mut *seed, b"SHA-512/256");
        let iv = crate::Digest::finish(seed);
        let mut sha = Self::new(512);
        sha.state = State::Wide(std::array::from_fn(|i| {
            u64::from_be_bytes(iv[8 * i..][..8].try_into().unwrap())
        }));
        sha.output = 32;
        sha
    }

    fn width(&self) -> usize {
        if matches!(self.state, State::Wide(_)) {
            128
        } else {
            64
        }
    }

    fn compress(&mut self) {
        match &mut self.state {
            State::One(h) => sha1(h, &self.block[..64]),
            State::Narrow(h) => sha256::compress(h, self.block.first_chunk().unwrap()),
            State::Wide(h) => sha512::compress(h, &self.block),
        }
    }
}

impl crate::Digest for Sha {
    fn update(&mut self, mut data: &[u8]) {
        let width = self.width();
        let mut used = self.bytes as usize % width;
        self.bytes += data.len() as u128;
        while !data.is_empty() {
            let n = data.len().min(width - used);
            self.block[used..used + n].copy_from_slice(&data[..n]);
            data = &data[n..];
            used += n;
            if used == width {
                self.compress();
                used = 0;
            }
        }
    }
    fn finish(mut self: Box<Self>) -> Vec<u8> {
        let width = self.width();
        let suffix = width / 8;
        let used = self.bytes as usize % width;
        self.block[used] = 0x80;
        self.block[used + 1..width].fill(0);
        if used >= width - suffix {
            self.compress();
            self.block[..width - suffix].fill(0);
        }
        let bits = (self.bytes * 8).to_be_bytes();
        self.block[width - suffix..width].copy_from_slice(&bits[16 - suffix..]);
        self.compress();
        let mut out: Vec<u8> = match &self.state {
            State::One(h) => h.iter().copied().flat_map(u32::to_be_bytes).collect(),
            State::Narrow(h) => h.iter().copied().flat_map(u32::to_be_bytes).collect(),
            State::Wide(h) => h.iter().copied().flat_map(u64::to_be_bytes).collect(),
        };
        out.truncate(self.output);
        out
    }
}

fn sha1(h: &mut [u32; 5], block: &[u8]) {
    let mut w = [0u32; 80];
    for (word, chunk) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes(chunk.try_into().unwrap());
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, word) in w.into_iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) ^ (!b & d), 0x5a827999),
            20..=39 => (b ^ c ^ d, 0x6ed9eba1),
            40..=59 => ((b & c) ^ (b & d) ^ (c & d), 0x8f1bbcdc),
            _ => (b ^ c ^ d, 0xca62c1d6),
        };
        let next = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(word);
        (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
    }
    for (s, v) in h.iter_mut().zip([a, b, c, d, e]) {
        *s = s.wrapping_add(v);
    }
}
