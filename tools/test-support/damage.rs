//! Damaged disks, the same ones on each run, for the drivers of other systems'
//! filesystems: what they say must be an error at the worst.

use std::ops::Range;

pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, end: usize) -> usize {
        ((self.next() >> 32) as usize) % end
    }

    pub fn bytes(&mut self, length: usize) -> Vec<u8> {
        (0..length).map(|_| self.next() as u8).collect()
    }
}

/// Change a few numbers of `disk`, most of them inside of `places`, to the
/// values that hurt: none, all, one more or less, a little, and anything.
pub fn damage(disk: &mut [u8], places: &[Range<usize>], random: &mut Random) {
    for _ in 0..1 + random.below(6) {
        let at = match random.below(8) {
            0 => random.below(disk.len() - 8),
            _ => {
                let place = &places[random.below(places.len())];
                place.start + random.below(place.len())
            }
        };
        let width = [1, 2, 4, 8][random.below(4)];
        let at = (at / width * width).min(disk.len() - width);
        let field = &mut disk[at..at + width];
        let mut was = [0; 8];
        was[..width].copy_from_slice(field);
        let was = u64::from_le_bytes(was);
        let now = match random.below(8) {
            0 => 0,
            1 => u64::MAX,
            2 => was.wrapping_add(1),
            3 => was.wrapping_sub(1),
            4 => random.below(64) as u64,
            5 => was ^ 1 << random.below(8 * width),
            6 => 1 << (8 * width - 1),
            _ => random.next(),
        };
        field.copy_from_slice(&now.to_le_bytes()[..width]);
    }
}
