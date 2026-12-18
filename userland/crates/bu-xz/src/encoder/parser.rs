//! Shortest path over a bounded lookahead. The model stays frozen while a
//! segment is priced, so each price is computed once and then looked up.
use super::{finder::length, *};

// Linear interpolation between powers of two approximates -log2(p).
// Prices use 64 units per bit. Trial symbols leave the model untouched.
static PRICES: [u16; TOTAL as usize] = {
    let mut table = [0; TOTAL as usize];
    let mut mass = 1u32;
    while mass < TOTAL {
        let log = mass.ilog2();
        table[mass as usize] = ((12 - log) * 64 - ((mass << 6) >> log)) as u16;
        mass += 1;
    }
    table
};
// Repeated squaring of a normalized Q31 mantissa gives one fractional
// log bit per step. Round to the nearest 1/64 bit after the seventh.
static LOG_PRICES: [u16; TOTAL as usize] = {
    let mut table = [0; TOTAL as usize];
    let mut mass = 1u32;
    while mass < TOTAL {
        let log = mass.ilog2();
        let mut x = (mass as u64) << (31 - log);
        let mut fraction = 0;
        let mut i = 0;
        while i < 7 {
            x = (x * x) >> 31;
            let bit = x >> 32;
            x >>= bit;
            fraction = fraction * 2 + bit as u32;
            i += 1;
        }
        table[mass as usize] = ((11 - log) * 64 - ((fraction + 1) >> 1)) as u16;
        mass += 1;
    }
    table
};
#[inline(always)]
fn cost<const LOG: bool>(prob: u16, bit: usize) -> u32 {
    // TOTAL - prob for a one, without a branch on an unpredictable bit.
    let flip = (bit as u16).wrapping_neg();
    let mass = (prob ^ flip).wrapping_sub(flip);
    let table = if LOG { &LOG_PRICES } else { &PRICES };
    u32::from(table[mass as usize & (TOTAL as usize - 1)])
}

// The leaves of a bit tree, from one pass over its inner nodes.
fn leaves<const LOG: bool, const N: usize>(tree: &[u16; N], base: u32) -> [u32; N] {
    let mut inner = [0; N];
    let mut leaf = [0; N];
    inner[1] = base;
    for node in 1..N {
        let zero = inner[node] + cost::<LOG>(tree[node], 0);
        let one = inner[node] + cost::<LOG>(tree[node], 1);
        if 2 * node < N {
            inner[2 * node] = zero;
            inner[2 * node + 1] = one;
        } else {
            leaf[2 * node - N] = zero;
            leaf[2 * node + 1 - N] = one;
        }
    }
    leaf
}

const LENGTHS: usize = MAX_LEN + 1;
struct Prices {
    // By normal or repeat match, position bits, and length.
    lengths: [[[u32; LENGTHS]; 16]; 2],
    // Lengths from 18 share one tree that few segments need.
    high: [bool; 2],
    // By length group and slot, with the fixed price of the direct bits.
    slots: [[u32; 64]; 4],
    near: [u32; 128],
    align: [u32; 16],
}
impl Prices {
    fn new() -> Self {
        Self {
            lengths: [[[0; LENGTHS]; 16]; 2],
            high: [false; 2],
            slots: [[0; 64]; 4],
            near: [0; 128],
            align: [0; 16],
        }
    }
    fn refresh<const LOG: bool>(&mut self, model: &Model) {
        self.high = [false; 2];
        for (prices, length) in self.lengths.iter_mut().zip(&model.lengths) {
            let low = cost::<LOG>(length.choice[0], 0);
            let mid = cost::<LOG>(length.choice[0], 1) + cost::<LOG>(length.choice[1], 0);
            for (p, prices) in prices[..=model.pb_mask].iter_mut().enumerate() {
                prices[2..10].copy_from_slice(&leaves::<LOG, 8>(&length.small[0][p], low));
                prices[10..18].copy_from_slice(&leaves::<LOG, 8>(&length.small[1][p], mid));
            }
        }
        for (prices, tree) in self.slots.iter_mut().zip(&model.slots) {
            *prices = leaves::<LOG, 64>(tree, 0);
            for (slot, price) in prices.iter_mut().enumerate().skip(14) {
                *price += (slot as u32 / 2 - 5) * 64;
            }
        }
        for (d, price) in self.near.iter_mut().enumerate().skip(4) {
            let slot = Model::slot(d);
            *price = reverse::<LOG>(&model.near[slot - 4], slot / 2 - 1, d);
        }
        for (d, price) in self.align.iter_mut().enumerate() {
            *price = reverse::<LOG>(&model.align, 4, d);
        }
    }
    #[inline(always)]
    fn lengths<const LOG: bool>(
        &mut self,
        model: &Model,
        rep: bool,
        pos: usize,
        last: usize,
    ) -> &[u32; LENGTHS] {
        let kind = usize::from(rep);
        if last >= 18 && !self.high[kind] {
            self.fill::<LOG>(model, kind);
        }
        &self.lengths[kind][pos & model.pb_mask & 15]
    }
    #[cold]
    #[inline(never)]
    fn fill<const LOG: bool>(&mut self, model: &Model, kind: usize) {
        self.high[kind] = true;
        let length = &model.lengths[kind];
        let base = cost::<LOG>(length.choice[0], 1) + cost::<LOG>(length.choice[1], 1);
        let high = leaves::<LOG, 256>(&length.high, base);
        for prices in &mut self.lengths[kind][..=model.pb_mask] {
            prices[18..].copy_from_slice(&high);
        }
    }
    // The part of a distance price that does not depend on the length.
    #[inline(always)]
    fn tail(&self, d: usize) -> u32 {
        if d < 128 {
            self.near[d]
        } else {
            self.align[d & 15]
        }
    }
}
fn reverse<const LOG: bool>(tree: &[u16], width: usize, d: usize) -> u32 {
    let mut node = 1;
    let mut price = 0;
    for i in 0..width {
        let bit = (d >> i) & 1;
        price += cost::<LOG>(tree[node], bit);
        node = 2 * node + bit;
    }
    price
}

// Each prefix of a known byte selects one probability, so no lookup
// waits for another. After a match the predicted byte selects the half
// of the table up to and including the first bit that differs from it.
#[inline(always)]
fn literal<const LOG: bool>(table: &[u16; 768], byte: u8, predict: Option<u8>) -> u32 {
    let path = 256 | byte as usize;
    let mut price = 0u32;
    if let Some(predict) = predict {
        let predicted = 256 | predict as usize;
        for shift in 0..8 {
            let prefix = path >> shift;
            let guess = predicted >> shift;
            let matched = usize::from(prefix >> 1 == guess >> 1);
            let node = (prefix >> 1) + (matched << (8 + (guess & 1)));
            price = price.wrapping_add(cost::<LOG>(table[node], prefix & 1));
        }
    } else {
        for shift in 0..8 {
            let prefix = path >> shift;
            price = price.wrapping_add(cost::<LOG>(table[prefix >> 1], prefix & 1));
        }
    }
    price
}

// How the cheapest path reaches a position. Its state follows from the
// path's previous position, so keep only what a relaxation decides.
#[derive(Clone, Copy)]
struct Link {
    // A repeat index, LITERAL, or a one-based distance plus LITERAL.
    from: u32,
    len: u16,
    // Length of a repeat after one literal. The token is either that
    // literal or a match immediately before it.
    resumed: u16,
}
const LITERAL: u32 = 4;
impl Link {
    #[inline(always)]
    fn new(from: u32, len: usize) -> Self {
        Self {
            from,
            len: len as u16,
            resumed: 0,
        }
    }
    #[inline(always)]
    fn token(self, byte: u8) -> Token {
        match self.from {
            LITERAL => Token::Literal(byte),
            k @ 0..LITERAL => Token::Rep(k as usize, self.len as usize),
            d => Token::Match((d - LITERAL) as usize, self.len as usize),
        }
    }
    #[inline(always)]
    fn span(self) -> usize {
        let resumed = if self.resumed == 0 {
            0
        } else {
            self.resumed as usize + usize::from(self.from != LITERAL)
        };
        self.len as usize + resumed
    }
}

// State as the search keeps it, small enough to copy in registers.
#[derive(Clone, Copy)]
struct Spot {
    kind: u32,
    reps: [u32; 4],
}
impl Spot {
    fn new(state: State) -> Self {
        Self {
            kind: state.kind as u32,
            reps: state.reps.map(|d| d as u32),
        }
    }
    #[inline(always)]
    fn literal(kind: u32) -> u32 {
        match kind {
            0..=3 => 0,
            4..=9 => kind - 3,
            _ => kind - 6,
        }
    }
    // The state after the path's link, as State::advance gives for its
    // tokens. A resumed match adds a literal and a repeat.
    #[inline(always)]
    fn after(self, link: Link) -> Self {
        let [a, b, c, d] = self.reps;
        let (kind, reps) = match link.from {
            LITERAL => (Self::literal(self.kind), self.reps),
            0 if link.len == 1 => (if self.kind < 7 { 9 } else { 11 }, self.reps),
            k @ 0..LITERAL => (
                if self.kind < 7 { 8 } else { 11 },
                match k {
                    0 => self.reps,
                    1 => [b, a, c, d],
                    2 => [c, a, b, d],
                    _ => [d, a, b, c],
                },
            ),
            from => (
                if self.kind < 7 { 7 } else { 10 },
                [from - LITERAL, a, b, c],
            ),
        };
        let kind = match (link.resumed, link.from) {
            (0, _) => kind,
            (_, LITERAL) if kind < 7 => 8,
            (_, LITERAL) => 11,
            _ if Self::literal(kind) < 7 => 8,
            _ => 11,
        };
        Self { kind, reps }
    }
}
#[inline(always)]
fn two(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

// Prices of the decisions at one position, from the cheapest path there.
struct Here<'a> {
    data: &'a [u8],
    at: usize,
    pos: usize,
    kind: usize,
    // Steps that a resumed match may still reach.
    room: usize,
}
pub(super) struct Parser {
    pub(super) finder: Finder,
    pub(super) model: Model,
    pub(super) state: State,
    prices: Box<Prices>,
    costs: Vec<u32>,
    links: Vec<Link>,
    states: Vec<Spot>,
    pub(super) tokens: Vec<Token>,
}
impl Parser {
    pub(super) fn new(o: Options) -> Result<Self> {
        Ok(Self {
            finder: Finder::new(o),
            model: Model::new(o.prop, true)?,
            state: State::default(),
            prices: Box::new(Prices::new()),
            costs: vec![],
            links: vec![],
            states: vec![],
            tokens: vec![],
        })
    }
    // Shortest path over a bounded lookahead, retaining the cheapest
    // history per position. End the search early at a long match.
    pub(super) fn parse(
        &mut self,
        rc: &mut Range,
        data: &[u8],
        start: usize,
        base: usize,
    ) -> Result<usize> {
        if self.finder.tree && self.finder.split {
            self.search::<true>(data, start, base);
        } else {
            self.search::<false>(data, start, base);
        }
        self.emit(rc, data, start)
    }
    fn emit(&mut self, rc: &mut Range, data: &[u8], start: usize) -> Result<usize> {
        let mut at = start;
        for &t in self.tokens.iter().rev() {
            symbol(&mut self.model, rc, self.state, data, at, t)?;
            self.state.advance(t);
            at += t.len()
        }
        Ok(at)
    }

    #[inline(always)]
    fn relax(&mut self, to: usize, cost: u32, link: Link) {
        if cost < self.costs[to] {
            self.costs[to] = cost;
            self.links[to] = link;
        }
    }
    // Offer the lengths of one match from first to last.
    #[inline(always)]
    fn run(
        &mut self,
        j: usize,
        (first, last): (usize, usize),
        from: u32,
        base: u32,
        rep: usize,
        p: usize,
    ) {
        if first > last {
            return;
        }
        let count = last - first + 1;
        let prices = &self.prices.lengths[rep][p & 15][first..][..count];
        let costs = &mut self.costs[j + first..][..count];
        let links = &mut self.links[j + first..][..count];
        for i in 0..count {
            let cost = base.wrapping_add(prices[i]);
            if cost < costs[i] {
                costs[i] = cost;
                links[i] = Link::new(from, first + i);
            }
        }
    }
    #[inline(always)]
    fn literal<const LOG: bool>(&self, here: &Here, at: usize, kind: usize, rep: usize) -> u32 {
        let prev = if at == 0 { 0 } else { here.data[at - 1] };
        let model = &self.model;
        // The low position bits survive a window slide.
        let pos = here.pos + (at - here.at);
        let context = ((pos & model.lp_mask) << model.lc) | (prev as usize >> (8 - model.lc));
        let predict = (kind >= 7).then(|| here.data[at - rep]);
        cost::<LOG>(model.is_match[kind][pos & model.pb_mask & 15], 0)
            + literal::<LOG>(&model.lit[context], here.data[at], predict)
    }
    // Price a repeat of the last distance from the is-match decision on.
    #[inline(always)]
    fn again<const LOG: bool>(&mut self, kind: usize, pos: usize, len: usize) -> u32 {
        let p = pos & self.model.pb_mask & 15;
        let prices = self.prices.lengths::<LOG>(&self.model, true, pos, len);
        prices[len]
            + cost::<LOG>(self.model.is_match[kind][p], 1)
            + cost::<LOG>(self.model.rep[kind][0], 1)
            + cost::<LOG>(self.model.rep[kind][1], 0)
            + cost::<LOG>(self.model.long[kind][p], 1)
    }
    // A cheaper prefix can evict a useful distance. Price the complete
    // sequence before discarding the state at the first mismatch. The
    // first token is already priced. A literal passes its own byte.
    #[inline(always)]
    fn resume<const LOG: bool>(
        &mut self,
        here: &Here,
        j: usize,
        d: usize,
        price: u32,
        first: Link,
    ) {
        let n = if first.from == LITERAL {
            0
        } else {
            first.len as usize
        };
        if n + 3 > here.room {
            return;
        }
        let data = here.data;
        let p = here.at + n + 1;
        if two(data, p) != two(data, p - d) {
            return;
        }
        let m = length(data, p, d, here.room - n - 1);
        let to = j + n + 1 + m;
        let mut price = price;
        let mut kind = here.kind;
        if n > 0 {
            if self.costs[to] <= price {
                return;
            }
            kind = match (first.from < LITERAL, kind < 7) {
                (true, true) => 8,
                (true, false) => 11,
                (false, true) => 7,
                (false, false) => 10,
            };
            price += self.literal::<LOG>(here, p - 1, kind, d);
        }
        kind = match kind {
            0..=3 => 0,
            4..=9 => kind - 3,
            _ => kind - 6,
        };
        if self.costs[to] <= price {
            return;
        }
        price += self.again::<LOG>(kind, here.pos + n + 1, m);
        self.relax(
            to,
            price,
            Link {
                resumed: m as u16,
                ..first
            },
        );
    }
    // Leave the cheapest path in tokens, last token first.
    fn search<const SPLIT: bool>(&mut self, data: &[u8], start: usize, base: usize) -> usize {
        let horizon = (data.len() - start).min(self.finder.horizon);
        let blank = Link::new(LITERAL, 0);
        self.costs.clear();
        self.costs.resize(horizon + MAX_LEN, u32::MAX);
        self.links.resize(horizon + MAX_LEN, blank);
        self.states.resize(horizon + 1, Spot::new(self.state));
        self.costs[0] = 0;
        self.links[0] = blank;
        self.states[0] = Spot::new(self.state);
        self.prices.refresh::<SPLIT>(&self.model);
        let mut end = horizon;
        let mut indexed = horizon;
        for j in 0..horizon {
            let at = start + j;
            let pos = base + at;
            // A match that stops the search consumes at least nice bytes,
            // so no lookup can run past the bytes this search indexes.
            let ahead = self.finder.nice.min(horizon - j);
            let head = self.finder.next(data, at, pos, ahead);
            self.finder.walk::<true>(data, at, pos, head);
            let from = self.costs[j];
            let spot = self.states[j];
            let here = Here {
                data,
                at,
                pos,
                kind: spot.kind as usize,
                room: horizon - j,
            };
            let kind = here.kind;
            let reps = spot.reps;
            let limit = MAX_LEN.min(data.len() - at);
            let p = pos & self.model.pb_mask & 15;
            let matched = from + cost::<SPLIT>(self.model.is_match[kind][p], 1);
            let rep = self.model.rep[kind];
            let repeat = matched + cost::<SPLIT>(rep[0], 1);
            let mut best = 1;
            let mut long = None;
            for (k, dist) in reps.into_iter().enumerate() {
                let dist = dist as usize;
                if dist > at || data[at] != data[at - dist] {
                    continue;
                }
                let n = length(data, at, dist, limit);
                // A repeat of one byte exists only for the last distance.
                if k > 0 && n < 2 {
                    continue;
                }
                let select = match k {
                    0 => cost::<SPLIT>(rep[1], 0),
                    1 => cost::<SPLIT>(rep[1], 1) + cost::<SPLIT>(rep[2], 0),
                    _ => {
                        cost::<SPLIT>(rep[1], 1)
                            + cost::<SPLIT>(rep[2], 1)
                            + cost::<SPLIT>(rep[3], k - 2)
                    }
                };
                let mut price = repeat + select;
                if k == 0 {
                    let long = self.model.long[kind][p];
                    if n < self.finder.nice && !(SPLIT && self.covered(j, n)) {
                        self.relax(j + 1, price + cost::<SPLIT>(long, 0), Link::new(0, 1));
                    }
                    price += cost::<SPLIT>(long, 1);
                }
                let full = price + self.prices.lengths::<SPLIT>(&self.model, true, pos, n)[n];
                if n >= self.finder.nice {
                    long = Some((full, Link::new(k as u32, n)));
                    break;
                }
                // Prefer a single longer match to splitting a run into
                // two tokens at the same distance. Only prune when the
                // far endpoint already has a path, even past the horizon.
                if SPLIT && k == 0 && self.covered(j, n) {
                    best = best.max(n);
                    continue;
                }
                self.run(j, (2, n), k as u32, price, 1, p);
                if SPLIT && n >= 2 {
                    self.resume::<SPLIT>(&here, j, dist, full, Link::new(k as u32, n));
                }
                best = best.max(n)
            }
            if long.is_none() {
                let normal = matched + cost::<SPLIT>(rep[0], 0);
                let pair = head.pair as usize;
                if best < 2
                    && pair <= at.min(self.finder.dict)
                    && two(data, at) == two(data, at - pair)
                {
                    let slot = Model::slot(pair - 1);
                    let price = normal + self.prices.slots[0][slot] + self.prices.tail(pair - 1);
                    self.run(j, (2, 2), pair as u32 + LITERAL, price, 0, p);
                    if self.finder.tree {
                        best = 2;
                    }
                }
                if !self.finder.tree {
                    self.finder.chain(data, at, pos, head.root, best, limit);
                }
                for index in 0..self.finder.candidates.len {
                    let (dist, n) = self.finder.candidates.get(index);
                    if n <= best {
                        continue;
                    }
                    let first = (best + 1).max(3);
                    best = n;
                    let from = dist as u32 + LITERAL;
                    let slot = Model::slot(dist - 1) & 63;
                    let price = normal + self.prices.tail(dist - 1);
                    let slots = &self.prices.slots;
                    let groups = [
                        price + slots[0][slot],
                        price + slots[1][slot],
                        price + slots[2][slot],
                        price + slots[3][slot],
                    ];
                    let last = groups[(n - 2).min(3)]
                        + self.prices.lengths::<SPLIT>(&self.model, false, pos, n)[n];
                    if n >= self.finder.nice {
                        long = Some((last, Link::new(from, n)));
                        break;
                    }
                    for k in first..5.min(n + 1) {
                        self.run(j, (k, k), from, groups[k - 2], 0, p);
                    }
                    self.run(j, (first.max(5), n), from, groups[3], 0, p);
                    if SPLIT {
                        self.resume::<SPLIT>(&here, j, dist, last, Link::new(from, n));
                    }
                }
            }
            if let Some((price, link)) = long {
                end = j + link.len as usize;
                self.relax(end, price, link);
                indexed = j + 1;
                break;
            }
            // Let the last tree matches reach past the search horizon.
            // Index the extra bytes once, after choosing the endpoint.
            if self.finder.tree && self.finder.automatic_tree {
                end = end.max(j + best);
            }
            let price = from + self.literal::<SPLIT>(&here, at, kind, reps[0] as usize);
            self.relax(j + 1, price, Link::new(LITERAL, 1));
            // The paths to the next position are priced, so it is settled.
            let link = self.links[j + 1];
            let next = self.states[j + 1 - link.span()].after(link);
            self.states[j + 1] = next;
            if SPLIT && next.reps[0] != reps[0] {
                self.resume::<SPLIT>(&here, j, reps[0] as usize, price, Link::new(LITERAL, 1));
            }
        }
        for k in indexed..end {
            let at = start + k;
            let head = self.finder.next(data, at, base + at, end - k);
            self.finder.walk::<false>(data, at, base + at, head);
        }
        self.tokens.clear();
        let mut p = end;
        while p > 0 {
            let link = self.links[p];
            if link.resumed != 0 {
                let m = link.resumed as usize;
                self.tokens.push(Token::Rep(0, m));
                p -= m;
                if link.from != LITERAL {
                    p -= 1;
                    self.tokens.push(Token::Literal(data[start + p]));
                }
            }
            p -= link.len as usize;
            self.tokens.push(link.token(data[start + p]));
        }
        end
    }
    // Whether the last match at the same distance already has a path to
    // the end of a run of n more bytes.
    #[inline(always)]
    fn covered(&self, j: usize, n: usize) -> bool {
        let link = self.links[j];
        link.len >= 2 && link.resumed == 0 && self.costs[j + n] != u32::MAX
    }
}

// The search sums table lookups. Replay its tokens one decision at a time
// through the model's own bit trees and expect the same total price.
#[cfg(test)]
struct Bitwise<const LOG: bool>(u32);
#[cfg(test)]
impl<const LOG: bool> Bits for Bitwise<LOG> {
    const UPDATE: bool = false;
    fn split(&mut self, prob: Option<u16>, bit: usize) -> Result<usize> {
        self.0 += prob.map_or(64, |p| cost::<LOG>(p, bit));
        Ok(bit)
    }
}
#[cfg(test)]
fn check_prices<const SPLIT: bool>(tree: bool) {
    // Edited copies of earlier bytes at many distances give repeats of
    // each distance, short and long matches, and resumed matches.
    let mut seed = 7u32;
    let mut random = move |n: usize| {
        seed = seed.wrapping_mul(0x9e3779b9).rotate_left(13) ^ 0x5bd1e995;
        (seed >> 8) as usize % n
    };
    let mut data: Vec<u8> = (0..4096).map(|_| random(40) as u8).collect();
    while data.len() < 200_000 {
        let n = [3, 6, 12, 30, 300][random(5)];
        let reach = [8, 200, 4000, data.len()][random(4)];
        let from = data.len() - 1 - random(reach);
        for k in from..from + n {
            data.push(if random(16) == 0 { 99 } else { data[k] });
        }
    }
    let mut parser = Parser::new(Options::default()).unwrap();
    parser.finder.tree = tree;
    parser.finder.split = SPLIT;
    let mut rc = Range::new();
    let mut seen = [0; 5];
    let mut start = 0;
    while start < data.len() {
        let len = parser.search::<SPLIT>(&data, start, 0);
        let mut price = Bitwise::<SPLIT>(0);
        let mut state = parser.state;
        let mut at = start;
        for &t in parser.tokens.iter().rev() {
            let prev = if at == 0 { 0 } else { data[at - 1] };
            let predict = data.get(at.wrapping_sub(state.reps[0]));
            let predict = predict.copied().unwrap_or(0);
            parser
                .model
                .token(&mut price, state, at, prev, predict, t)
                .unwrap();
            state.advance(t);
            at += t.len();
            seen[match t {
                Token::Rep(k, _) => k,
                _ => 4,
            }] += 1;
        }
        assert_eq!(at, start + len);
        assert_eq!(price.0, parser.costs[len], "segment at {start}");
        start = parser.emit(&mut rc, &data, start).unwrap();
        assert_eq!(start, at);
    }
    assert!(seen.iter().all(|&n| n > 20), "{seen:?}");
}
#[test]
fn table_prices_agree_with_individual_decisions() {
    check_prices::<false>(false);
    check_prices::<false>(true);
    check_prices::<true>(true);
}

#[test]
fn a_pair_repeated_after_4_gib_is_not_a_match() {
    for tree in [false, true] {
        let mut parser = Parser::new(Options::default()).unwrap();
        parser.finder.tree = tree;
        for base in [0, 1 << 32] {
            assert_eq!(parser.search::<true>(b"AB", 0, base), 2);
            let literals = |t: &Token| matches!(t, Token::Literal(_));
            assert!(parser.tokens.iter().all(literals));
        }
    }
}
