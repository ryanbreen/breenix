// Store consecutive ranks in the low-to-high bytes of each word.
// Only ranks below the alphabet length are used. Any padding follows
// the real occurrence of a byte, even when the alphabet includes zero.
pub(super) struct Dictionary([u64; 32]);

impl Dictionary {
    pub(super) fn new(alphabet: &[u8]) -> Self {
        let mut words = [0; 32];
        for (i, &b) in alphabet.iter().enumerate() {
            words[i / 8] |= u64::from(b) << (8 * (i % 8));
        }
        Self(words)
    }

    pub(super) fn front(&self) -> u8 {
        self.0[0] as u8
    }

    // Insert carry at the bottom and eject the byte at shift.
    fn insert(word: u64, carry: u64, shift: u32) -> u64 {
        let keep = 0xffff_ffff_ffff_ff00 << shift;
        (word & keep) | (((word << 8) | carry) & !keep)
    }

    pub(super) fn encode(&mut self, byte: u8) -> usize {
        const ONES: u64 = 0x0101_0101_0101_0101;
        let needle = u64::from(byte) * ONES;
        let mut carry = u64::from(byte);
        for (i, word) in self.0.iter_mut().enumerate() {
            // Subtracting one sets the high bit of a zero byte. A
            // borrow may mark later lanes, but the first match is exact.
            let diff = *word ^ needle;
            let matches = diff.wrapping_sub(ONES) & !diff & (ONES << 7);
            if matches != 0 {
                let lane = matches.trailing_zeros() / 8;
                *word = Self::insert(*word, carry, lane * 8);
                return i * 8 + lane as usize;
            }
            let next = *word >> 56;
            *word = (*word << 8) | carry;
            carry = next;
        }
        unreachable!("the alphabet contains every block byte")
    }

    pub(super) fn decode(&mut self, rank: usize) -> u8 {
        let (prefix, rest) = self.0.split_at_mut(rank / 8);
        let shift = (rank % 8 * 8) as u32;
        let byte = (rest[0] >> shift) as u8;
        let mut carry = u64::from(byte);
        for word in prefix {
            let next = *word >> 56;
            *word = (*word << 8) | carry;
            carry = next;
        }
        rest[0] = Self::insert(rest[0], carry, shift);
        byte
    }
}

#[cfg(test)]
mod tests {
    use super::Dictionary;

    #[test]
    fn promotion_matches_byte_rotation() {
        for len in [7, 9, 255, 256] {
            let mut bytes: Vec<_> = (0..len).map(|i| i as u8).collect();
            let mut encoder = Dictionary::new(&bytes);
            let mut decoder = Dictionary::new(&bytes);
            for rank in (0..len).rev().chain(0..len) {
                let byte = bytes[rank];
                assert_eq!(encoder.encode(byte), rank);
                assert_eq!(decoder.decode(rank), byte);
                bytes[..=rank].rotate_right(1);
                assert_eq!(encoder.0, Dictionary::new(&bytes).0);
                assert_eq!(decoder.0, encoder.0);
            }
        }
    }
}
