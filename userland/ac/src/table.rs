//! A hash table that lists its entries in the reference's order. `ac -p`
//! prints users in the order its table holds them, which was found by giving
//! the reference files with 1 to 500 users: the hash is base 31 over a name's
//! bytes, the table starts with 7 buckets and grows four times over before an
//! entry would fill more than six tenths of it, a bucket lists its newest
//! entry first, and a table that is emptied keeps its size.
pub struct Table<V> {
    buckets: Vec<Vec<(Vec<u8>, V)>>,
    len: usize,
}

const START: usize = 7;

fn slot(name: &[u8], buckets: usize) -> usize {
    let hash = name.iter().fold(0u64, |h, &b| h.wrapping_mul(31).wrapping_add(b.into()));
    (hash % buckets as u64) as usize
}

fn empty<V>(buckets: usize) -> Vec<Vec<(Vec<u8>, V)>> {
    std::iter::repeat_with(Vec::new).take(buckets).collect()
}

impl<V> Table<V> {
    pub fn new() -> Self {
        Self { buckets: empty(START), len: 0 }
    }

    pub fn get_mut(&mut self, name: &[u8]) -> Option<&mut V> {
        let at = slot(name, self.buckets.len());
        self.buckets[at].iter_mut().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    /// Add a name that is not in the table.
    pub fn insert(&mut self, name: &[u8], value: V) {
        self.len += 1;
        if self.len * 10 > self.buckets.len() * 6 {
            let size = self.buckets.len() * 4;
            for (name, value) in std::mem::replace(&mut self.buckets, empty(size)).into_iter().flatten() {
                self.buckets[slot(&name, size)].insert(0, (name, value));
            }
        }
        let at = slot(name, self.buckets.len());
        self.buckets[at].insert(0, (name.to_vec(), value));
    }

    pub fn remove(&mut self, name: &[u8]) -> Option<V> {
        let at = slot(name, self.buckets.len());
        let place = self.buckets[at].iter().position(|(n, _)| n == name)?;
        self.len -= 1;
        Some(self.buckets[at].remove(place).1)
    }

    pub fn clear(&mut self) {
        self.buckets.iter_mut().for_each(Vec::clear);
        self.len = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &V)> {
        self.buckets.iter().flatten().map(|(n, v)| (n.as_slice(), v))
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.buckets.iter_mut().flatten().map(|(_, v)| v)
    }
}
