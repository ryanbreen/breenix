//! Circular variant of induced sorting after Nong, Zhang, and Chan,
//! "Two Efficient Algorithms for Linear Time Suffix Array Construction" (2011).
//! Sort the rotations from Tsai §2.2.1.2 directly. Position 0 follows
//! the last symbol, so the sort needs no sentinel.

const VACANT: u32 = 0;
// Blocks have at most 900,000 positions. Reserve the high bit for the
// type of the preceding rotation while inducing the order.
const PREV_S: u32 = 1 << 31;

// For small two-byte buckets a single radix pass and short local sorts
// can finish the BWT directly. Keep the six following bytes as a big-endian
// key, then a flag for rotation zero and the preceding byte. If any eight
// bytes tie, only the full circular sort can decide their relative order.
fn sparse(block: &[u8]) -> Option<(Vec<u8>, usize)> {
    if block.len() < 65536 {
        return None;
    }
    let mut ring = Vec::with_capacity(block.len() + 8);
    ring.push(block[block.len() - 1]);
    ring.extend_from_slice(block);
    ring.extend_from_slice(&block[..7]);
    let mut ends = vec![0u32; 1 << 16];
    for pair in ring[1..block.len() + 2].windows(2) {
        let count = &mut ends[u16::from_be_bytes([pair[0], pair[1]]) as usize];
        *count += 1;
        if *count > 64 {
            return None;
        }
    }
    let mut total = 0;
    for end in &mut ends {
        let count = *end;
        *end = total;
        total += count;
    }
    let mut keys = vec![0u64; block.len()];
    for (i, window) in ring.windows(9).enumerate() {
        let prefix = u64::from_be_bytes(window[1..].try_into().unwrap());
        let cursor = &mut ends[(prefix >> 48) as usize];
        keys[*cursor as usize] = (prefix << 16) | (u64::from(i == 0) << 8) | u64::from(window[0]);
        *cursor += 1;
    }
    let mut start = 0;
    for end in ends {
        let bucket = &mut keys[start..end as usize];
        bucket.sort_unstable();
        if bucket.windows(2).any(|w| w[0] >> 16 == w[1] >> 16) {
            return None;
        }
        start = end as usize;
    }
    let origin = keys.iter().position(|key| key & 256 != 0).unwrap();
    Some((keys.into_iter().map(|key| key as u8).collect(), origin))
}

pub fn transform(block: &[u8]) -> (Vec<u8>, usize) {
    if let Some(result) = sparse(block) {
        return result;
    }
    let mut last = Vec::with_capacity(block.len());
    let mut origin = 0;
    for pos in rotations(block, 256) {
        if pos == 0 {
            origin = last.len();
        }
        last.push(block[predecessor(pos, block.len())]);
    }
    (last, origin)
}

fn predecessor(pos: u32, n: usize) -> usize {
    if pos == 0 {
        n - 1
    } else {
        pos.wrapping_sub(1) as usize
    }
}

struct Buckets<'a, T> {
    text: &'a [T],
    lms: Vec<bool>,
    ends: Vec<u32>,
}
impl<T: Copy + Ord + Into<u32>> Buckets<'_, T> {
    // Place leftmost S (LMS) rotations at bucket tails. The forward pass
    // induces their L predecessors, and the reverse pass induces S.
    // On equal symbols the predecessor inherits the current type, so
    // the comparison is strict for L and inclusive for S.
    fn induce(&self, seeds: &[u32]) -> Vec<u32> {
        // Complement tagged indices until the final visit to each slot.
        // This keeps the zero-filled workspace distinct from rotation 0.
        let mut sa = vec![VACANT; self.text.len()];
        let mut cursor = self.ends.clone();
        for &s in seeds.iter().rev() {
            let tail = &mut cursor[self.text[s as usize].into() as usize];
            *tail -= 1;
            sa[*tail as usize] = !s;
        }
        cursor[0] = 0;
        cursor[1..].copy_from_slice(&self.ends[..self.ends.len() - 1]);
        for i in 0..sa.len() {
            // LMS seeds have L predecessors. Skip vacancies and S predecessors.
            if !sa[i] < PREV_S {
                let p = predecessor(!sa[i], sa.len());
                let q = predecessor(p as u32, sa.len());
                let head = &mut cursor[self.text[p].into() as usize];
                sa[*head as usize] = !(p as u32 | (u32::from(self.text[q] < self.text[p]) << 31));
                *head += 1;
            }
        }
        cursor.copy_from_slice(&self.ends);
        for i in (0..sa.len()).rev() {
            // An S rotation sorts before its successor, so the reverse
            // scan fills its slot before visiting it. Strip the tag here.
            debug_assert_ne!(sa[i], VACANT);
            sa[i] = !sa[i];
            if sa[i] >= PREV_S {
                sa[i] &= !PREV_S;
                let p = predecessor(sa[i], sa.len());
                let q = predecessor(p as u32, sa.len());
                let tail = &mut cursor[self.text[p].into() as usize];
                *tail -= 1;
                sa[*tail as usize] = !(p as u32 | (u32::from(self.text[q] <= self.text[p]) << 31));
            }
        }
        sa
    }

    // Compare from one LMS boundary through the next, including both.
    fn equal(&self, mut a: usize, mut b: usize) -> bool {
        loop {
            if self.text[a] != self.text[b] {
                return false;
            }
            a = if a + 1 == self.text.len() { 0 } else { a + 1 };
            b = if b + 1 == self.text.len() { 0 } else { b + 1 };
            if self.lms[a] || self.lms[b] {
                return self.lms[a] && self.lms[b] && self.text[a] == self.text[b];
            }
        }
    }
}

fn rotations<T: Copy + Ord + Into<u32>>(text: &[T], alphabet: usize) -> Vec<u32> {
    let n = text.len();
    // The final run's type depends on the first unequal symbol after
    // wrapping. A constant ring has no LMS positions and its rotations tie.
    let Some(&different) = text.iter().find(|&&v| v != text[n - 1]) else {
        return (0..n as u32).rev().collect();
    };
    let mut ends = vec![0; alphabet];
    let mut lms = vec![false; n];
    let mut positions = Vec::with_capacity(n / 2);
    let mut small = text[n - 1] < different;
    for i in (0..n).rev() {
        ends[text[i].into() as usize] += 1;
        let p = predecessor(i as u32, n);
        let prev_small = text[p] < text[i] || (text[p] == text[i] && small);
        if small && !prev_small {
            lms[i] = true;
            positions.push(i as u32);
        }
        small = prev_small;
    }
    positions.reverse();
    for i in 1..alphabet {
        ends[i] += ends[i - 1];
    }
    let buckets = Buckets { text, lms, ends };
    let mut order = buckets.induce(&positions);
    // Compact in place. A non-boundary leaves the write cursor in place
    // for the next rotation to overwrite.
    let mut count = 0;
    for i in 0..n {
        let pos = order[i];
        order[count] = pos;
        count += usize::from(buckets.lms[pos as usize]);
    }
    order.truncate(count);
    // Two boundaries cannot be adjacent, so half-size indexing is unique.
    let mut names = vec![0; n.div_ceil(2)];
    let mut name = 0u32;
    for pair in order.windows(2) {
        if !buckets.equal(pair[0] as usize, pair[1] as usize) {
            name += 1;
        }
        names[pair[1] as usize / 2] = name;
    }
    if name as usize + 1 != positions.len() {
        drop(order);
        let reduced: Vec<_> = positions.iter().map(|&p| names[p as usize / 2]).collect();
        drop(names);
        order = rotations(&reduced, name as usize + 1);
        for index in &mut order {
            *index = positions[*index as usize];
        }
    }
    buckets.induce(&order)
}

#[cfg(test)]
mod tests {
    use super::transform;

    #[test]
    fn sparse_rotations_match_induced_sort() {
        // Exercise the circular prefix at both ends and a tie across the seam.
        let mut seed = 1u32;
        let mut block: Vec<_> = (0..100_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        for tied in [false, true] {
            if tied {
                block.copy_within(99_996.., 100);
                block.copy_within(..4, 104);
            }
            let order = super::rotations(&block, 256);
            let (last, origin) = transform(&block);
            assert_eq!(order[origin], 0);
            for (&pos, byte) in order.iter().zip(last) {
                assert_eq!(byte, block[super::predecessor(pos, block.len())]);
            }
        }
    }

    #[test]
    fn rotations_match_explicit_sort() {
        // Cover wraparound runs, repeated rotations, and both byte extremes.
        for len in 1..=9 {
            for mut word in 0..3usize.pow(len) {
                let block: Vec<_> = (0..len)
                    .map(|_| {
                        let byte = [0, 1, 255][word % 3];
                        word /= 3;
                        byte
                    })
                    .collect();
                let n = block.len();
                let twice = block.repeat(2);
                let mut rotations: Vec<_> = (0..n).collect();
                rotations.sort_by_key(|&i| &twice[i..i + n]);
                let expected: Vec<_> = rotations.iter().map(|&i| twice[i + n - 1]).collect();
                let (last, origin) = transform(&block);
                assert_eq!(last, expected, "{block:?}");
                let start = rotations[origin];
                assert_eq!(&twice[start..start + n], block, "{block:?}");
            }
        }
    }
}
