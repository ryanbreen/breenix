//! Aho & Corasick (1975), failure and output links. At the root only,
//! use the bad-character shift of Commentz-Walter (1979) on a window
//! as wide as the shortest key. No shift can discard a partial match.
use bu_bytes::ByteSlice;
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
};

#[derive(Default)]
struct Node {
    edges: HashMap<u32, usize>,
    fail: usize,
    output: Option<usize>,
    depth: usize,
    literal: bool,
}

pub struct Trie {
    nodes: Vec<Node>,
    fold: bool,
    width: usize,
    longest: usize,
    shift: [usize; 128],
}

fn raw_key(b: u8) -> u32 {
    0x110000 + u32::from(b)
}

fn folded(bytes: &[u8]) -> impl Iterator<Item = (u32, usize)> + '_ {
    bu_locale::units(bytes).map(|(c, raw)| {
        // Disjoint from Unicode scalars, including a real U+FFFD.
        let key = if raw.len() == 1 && !raw[0].is_ascii() {
            raw_key(raw[0])
        } else {
            bu_regex::fold(c) as u32
        };
        (key, raw.len())
    })
}

impl Trie {
    pub fn new(fold: bool) -> Self {
        Self {
            nodes: vec![Node::default()],
            fold,
            width: usize::MAX,
            longest: 0,
            shift: [0; 128],
        }
    }

    pub fn insert(&mut self, bytes: &[u8]) {
        let mut at = 0;
        // Case-sensitive literals may start or end inside a UTF-8 scalar.
        let (raw, unicode) = bytes.split_at(if self.fold { 0 } else { bytes.len() });
        for key in raw
            .iter()
            .copied()
            .map(u32::from)
            .chain(folded(unicode).map(|(k, _)| k))
        {
            let next = self.nodes.len();
            let depth = self.nodes[at].depth + 1;
            at = *self.nodes[at].edges.entry(key).or_insert(next);
            if at == next {
                self.nodes.push(Node {
                    depth,
                    ..Default::default()
                });
            }
        }
        self.width = self.width.min(self.nodes[at].depth);
        self.longest = self.longest.max(self.nodes[at].depth);
        self.nodes[at].literal = true;
    }

    fn step(&self, mut at: usize, key: u32) -> usize {
        loop {
            if let Some(&next) = self.nodes[at].edges.get(&key) {
                return next;
            }
            if at == 0 {
                return 0;
            }
            at = self.nodes[at].fail;
        }
    }

    pub fn finish(&mut self) {
        self.shift.fill(self.width);
        let mut queue = VecDeque::from([0]);
        while let Some(at) = queue.pop_front() {
            let depth = self.nodes[at].depth + 1;
            let edges = self.nodes[at].edges.clone();
            for (key, child) in edges {
                if depth <= self.width && key < 128 {
                    self.shift[key as usize] = self.width - depth;
                }
                let fail = if at == 0 {
                    0
                } else {
                    self.step(self.nodes[at].fail, key)
                };
                let suffix = &self.nodes[fail];
                let output = if suffix.literal {
                    Some(fail)
                } else {
                    suffix.output
                };
                self.nodes[child].fail = fail;
                self.nodes[child].output = output;
                queue.push_back(child);
            }
        }
    }

    /// Earliest valid literal.
    pub fn find(
        &self,
        bytes: &[u8],
        mut from: usize,
        word: bool,
        exact: bool,
        ascii: bool,
    ) -> Option<Range<usize>> {
        while self.fold && !bytes.is_boundary(from) {
            from += 1;
        }
        if self.width > bytes.len() - from {
            return None;
        }
        // A folded scalar may change byte width. Retain only the boundaries
        // that a key ending here can reach.
        let mut offsets = VecDeque::new();
        let mut units = folded(&bytes[from..]);
        let variable_width = self.fold && !ascii;
        if variable_width {
            offsets.push_back(from);
        }
        let mut at = 0;
        let mut i = 0;
        let mut best: Option<Range<usize>> = None;
        let mut stop = usize::MAX;
        loop {
            let end = if !variable_width {
                from + i
            } else {
                offsets[offsets.len() - 1]
            };
            let mut record = |state: usize, end: usize, partial: usize, stop: &mut usize| {
                let mut output = Some(state);
                while let Some(id) = output {
                    let node = &self.nodes[id];
                    if node.depth < partial {
                        // This suffix would begin inside the scalar.
                        break;
                    }
                    output = node.output;
                    if !node.literal {
                        continue;
                    }
                    let depth = node.depth - partial;
                    let start = if !variable_width {
                        end - depth
                    } else {
                        offsets[offsets.len() - 1 - depth]
                    };
                    if exact && start != 0 || word && super::search::ends_word(&bytes[..start]) {
                        continue;
                    }
                    if (!exact || end == bytes.len())
                        && (!word || !super::search::starts_word(&bytes[end..]))
                        && best.as_ref().is_none_or(|r| start <= r.start)
                    {
                        best = Some(start..end);
                        *stop = i - depth + self.longest;
                    }
                }
            };
            record(at, end, 0, &mut stop);
            if end == bytes.len() || i >= stop {
                break;
            }
            let key = if !variable_width {
                let key = |j: usize| {
                    if self.fold {
                        bytes[j].to_ascii_lowercase()
                    } else {
                        bytes[j]
                    }
                };
                if ascii && at == 0 && self.width > 1 {
                    if bytes.len() - end < self.width {
                        break;
                    }
                    // Align the window's last byte with its rightmost possible
                    // occurrence in the dictionary's width-symbol prefixes.
                    let skip = self.shift[key(end + self.width - 1) as usize];
                    if skip != 0 {
                        i += skip;
                        continue;
                    }
                }
                u32::from(key(end))
            } else {
                let Some((key, len)) = units.next() else {
                    break;
                };
                // A folded literal can end on a proper byte prefix of this
                // scalar. Follow the same trie for those endings only, then
                // resume from the original state with the folded scalar.
                let mut prefix = at;
                for n in 1..len {
                    prefix = self.step(prefix, raw_key(bytes[end + n - 1]));
                    if self.nodes[prefix].depth < n {
                        break;
                    }
                    record(prefix, end + n, n, &mut stop);
                }
                if offsets.len() > self.longest {
                    offsets.pop_front();
                }
                offsets.push_back(end + len);
                key
            };
            at = self.step(at, key);
            i += 1;
        }
        best
    }
}
