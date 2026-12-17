//! Induced suffix sorting after Nong, Zhang, and Chan, "Two Efficient
//! Algorithms for Linear Time Suffix Array Construction" (2011). Use the
//! doubled string from Tsai §2.2.1.2, with a unique smallest suffix.
//! The suffix array and recursive names use u32: even twice the largest
//! block plus the sentinel fits. Each recursive text is at most half as long.

const VACANT: u32 = u32::MAX;

pub fn transform(block: &[u8]) -> (Vec<u8>, usize) {
    let n = block.len();
    let mut text = Vec::with_capacity(2 * n + 1);
    text.extend(block.iter().map(|&b| u32::from(b) + 1));
    text.extend_from_within(..);
    text.push(0);
    let mut last = Vec::with_capacity(n);
    let mut origin = 0;
    for pos in suffixes(&text, 257) {
        let i = pos as usize;
        if i < n {
            if i == 0 {
                origin = last.len();
            }
            last.push(block[if i == 0 { n - 1 } else { i - 1 }]);
        }
    }
    (last, origin)
}

struct Buckets<'a> {
    text: &'a [u32],
    small: Vec<bool>,
    ends: Vec<u32>,
}
impl Buckets<'_> {
    fn boundary(&self, i: usize) -> bool {
        i != 0 && self.small[i] && !self.small[i - 1]
    }

    // Place leftmost S suffixes at bucket tails. The forward pass
    // induces their L predecessors, and the reverse pass induces S.
    fn induce(&self, seeds: &[u32]) -> Vec<u32> {
        let mut sa = vec![VACANT; self.text.len()];
        let mut cursor = self.ends.clone();
        for &s in seeds.iter().rev() {
            let tail = &mut cursor[self.text[s as usize] as usize];
            *tail -= 1;
            sa[*tail as usize] = s;
        }
        cursor[0] = 0;
        cursor[1..].copy_from_slice(&self.ends[..self.ends.len() - 1]);
        for i in 0..sa.len() {
            let p = sa[i].wrapping_sub(1) as usize;
            if p < sa.len() && !self.small[p] {
                let head = &mut cursor[self.text[p] as usize];
                sa[*head as usize] = p as u32;
                *head += 1;
            }
        }
        cursor.copy_from_slice(&self.ends);
        for i in (0..sa.len()).rev() {
            let p = sa[i].wrapping_sub(1) as usize;
            if p < sa.len() && self.small[p] {
                let tail = &mut cursor[self.text[p] as usize];
                *tail -= 1;
                sa[*tail as usize] = p as u32;
            }
        }
        sa
    }

    fn equal(&self, a: usize, b: usize) -> bool {
        for k in 0.. {
            if self.text[a + k] != self.text[b + k] {
                return false;
            }
            if k != 0 && (self.boundary(a + k) || self.boundary(b + k)) {
                return self.boundary(a + k) && self.boundary(b + k);
            }
        }
        unreachable!()
    }
}

fn suffixes(text: &[u32], alphabet: usize) -> Vec<u32> {
    let n = text.len();
    let mut ends = vec![0; alphabet];
    for &v in text {
        ends[v as usize] += 1;
    }
    for i in 1..alphabet {
        ends[i] += ends[i - 1];
    }
    let mut small = vec![true; n];
    for i in (0..n - 1).rev() {
        small[i] = text[i] < text[i + 1] || (text[i] == text[i + 1] && small[i + 1]);
    }
    let buckets = Buckets { text, small, ends };
    let positions: Vec<u32> = (1..n)
        .filter(|&i| buckets.boundary(i))
        .map(|i| i as u32)
        .collect();
    let mut order = buckets.induce(&positions);
    order.retain(|&s| buckets.boundary(s as usize));
    // Two boundaries cannot be adjacent, so half-size indexing is unique.
    let mut names = vec![0; n.div_ceil(2)];
    let mut name = 0;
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
        order = suffixes(&reduced, name as usize + 1);
        for index in &mut order {
            *index = positions[*index as usize];
        }
    }
    buckets.induce(&order)
}
