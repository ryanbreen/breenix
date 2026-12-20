//! Short Weierstrass curves with a = -3 and cofactor one (SP 800-186).
//! Internal limbs are little-endian. Field elements use Montgomery form,
//! while wire values and scalar bits use ordinary integers.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Num<const N: usize>([u64; N]);

impl<const N: usize> Num<N> {
    const ZERO: Self = Self([0; N]);
    const ONE: Self = {
        let mut limbs = [0; N];
        limbs[0] = 1;
        Self(limbs)
    };

    fn read(bytes: &[u8]) -> Self {
        let mut out = Self::ZERO;
        for (word, chunk) in out.0.iter_mut().zip(bytes.rchunks(8)) {
            *word = chunk.iter().fold(0, |v, &b| v << 8 | u64::from(b));
        }
        out
    }

    fn write(self, bytes: &mut [u8]) {
        for (chunk, word) in bytes.rchunks_exact_mut(8).zip(self.0) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
    }

    fn bits(self) -> impl Iterator<Item = u64> {
        self.0
            .into_iter()
            .rev()
            .flat_map(|x| (0..64).rev().map(move |i| x >> i & 1))
    }

    fn zero_bit(self) -> u64 {
        let v = self.0.into_iter().fold(0, |a, b| a | b);
        1 ^ ((v | v.wrapping_neg()) >> 63)
    }

    fn select(self, other: Self, bit: u64) -> Self {
        // Keep the mask opaque so the optimizer cannot turn selection
        // back into a branch on the scalar or a carry.
        let mask = std::hint::black_box(bit.wrapping_neg());
        Self(std::array::from_fn(|i| {
            self.0[i] ^ ((self.0[i] ^ other.0[i]) & mask)
        }))
    }

    fn sub(self, rhs: Self) -> (Self, u64) {
        let mut borrow = 0;
        let words = std::array::from_fn(|i| {
            let d = i128::from(self.0[i])
                .wrapping_sub(i128::from(rhs.0[i]))
                .wrapping_sub(borrow);
            borrow = -(d >> 64);
            d as u64
        });
        (Self(words), borrow as u64)
    }

    // The full value (top * R + self) is below 2m, where R = 2^(64N).
    fn reduce(self, top: u64, m: Self) -> Self {
        let (difference, borrow) = self.sub(m);
        difference.select(self, borrow & (top ^ 1))
    }

    fn add_mod(self, b: Self, m: Self) -> Self {
        let mut carry = 0;
        let words = std::array::from_fn(|i| {
            let sum = u128::from(self.0[i])
                .wrapping_add(u128::from(b.0[i]))
                .wrapping_add(carry);
            carry = sum >> 64;
            sum as u64
        });
        Self(words).reduce(carry as u64, m)
    }
}

struct Field<const N: usize> {
    m: Num<N>,
    factor: u64,
}

impl<const N: usize> Field<N> {
    const fn new(m: Num<N>) -> Self {
        // Newton iteration doubles the number of correct inverse bits.
        let mut inv = 1u64;
        let mut i = 0;
        while i < 6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(m.0[0].wrapping_mul(inv)));
            i += 1;
        }
        Self {
            m,
            factor: inv.wrapping_neg(),
        }
    }

    fn one(&self) -> Num<N> {
        // Each modulus has its top bit set, so R mod m = R - m.
        Num::ZERO.sub(self.m).0
    }

    fn encode(&self, mut x: Num<N>) -> Num<N> {
        for _ in 0..64 * N {
            x = self.add(x, x);
        }
        x
    }

    fn decode(&self, x: Num<N>) -> Num<N> {
        self.mul(x, Num::ONE)
    }

    fn add(&self, a: Num<N>, b: Num<N>) -> Num<N> {
        a.add_mod(b, self.m)
    }

    fn sub(&self, a: Num<N>, b: Num<N>) -> Num<N> {
        let (d, borrow) = a.sub(b);
        // Subtract R-m on underflow, which adds m modulo R.
        d.select(d.sub(self.one()).0, borrow)
    }

    // Montgomery product a*b/R. Each round adds one column of a*b,
    // then a multiple of m that clears the low limb. Shift out that
    // limb unconditionally. The accumulator stays below 2m.
    fn mul(&self, a: Num<N>, b: Num<N>) -> Num<N> {
        // (2^64-1)^2 + 2(2^64-1) fits exactly. Explicit wrapping
        // operations keep overflow checks out of the secret path.
        fn mac(a: u64, b: u64, c: u64, carry: u128) -> u128 {
            (u128::from(a) * u128::from(b))
                .wrapping_add(u128::from(c))
                .wrapping_add(carry)
        }
        let mut t = [0u64; N];
        let mut high = 0u128;
        for word in b.0 {
            let mut carry = 0;
            for (dst, x) in t.iter_mut().zip(a.0) {
                let v = mac(x, word, *dst, carry);
                *dst = v as u64;
                carry = v >> 64;
            }
            high = high.wrapping_add(carry);
            let q = t[0].wrapping_mul(self.factor);
            carry = mac(q, self.m.0[0], t[0], 0) >> 64;
            for i in 1..N {
                let v = mac(q, self.m.0[i], t[i], carry);
                t[i - 1] = v as u64;
                carry = v >> 64;
            }
            high = high.wrapping_add(carry);
            t[N - 1] = high as u64;
            high >>= 64;
        }
        Num(t).reduce(high as u64, self.m)
    }

    fn square(&self, a: Num<N>) -> Num<N> {
        self.mul(a, a)
    }
    fn twice(&self, a: Num<N>) -> Num<N> {
        self.add(a, a)
    }
    fn triple(&self, a: Num<N>) -> Num<N> {
        self.add(self.twice(a), a)
    }

    fn inverse(&self, a: Num<N>) -> Num<N> {
        let mut r = self.one();
        let exponent = self.m.sub(Num::ONE).0.sub(Num::ONE).0;
        for bit in exponent.bits() {
            r = self.square(r);
            if bit != 0 {
                // Only the fixed, public exponent m-2.
                r = self.mul(r, a);
            }
        }
        r
    }
}

#[derive(Clone, Copy)]
struct Affine<const N: usize>(Num<N>, Num<N>);

// Jacobian coordinates (X/Z², Y/Z³). Z=0 represents infinity.
#[derive(Clone, Copy)]
struct Point<const N: usize>(Num<N>, Num<N>, Num<N>);

impl<const N: usize> Point<N> {
    const INFINITY: Self = Self(Num::ZERO, Num::ZERO, Num::ZERO);

    fn select(self, other: Self, bit: u64) -> Self {
        Self(
            self.0.select(other.0, bit),
            self.1.select(other.1, bit),
            self.2.select(other.2, bit),
        )
    }

    fn double(self, f: &Field<N>) -> Self {
        let Self(x, y, z) = self;
        let zz = f.square(z);
        let yy = f.square(y);
        let m = f.triple(f.mul(f.sub(x, zz), f.add(x, zz)));
        let s = f.twice(f.twice(f.mul(x, yy)));
        let u = f.sub(f.square(m), f.twice(s));
        let v = f.sub(
            f.mul(m, f.sub(s, u)),
            f.twice(f.twice(f.twice(f.square(yy)))),
        );
        Self(u, v, f.twice(f.mul(y, z)))
    }

    fn add(self, Affine(a, b): Affine<N>, f: &Field<N>) -> Self {
        let Self(x, y, z) = self;
        let zz = f.square(z);
        let dx = f.sub(f.mul(a, zz), x);
        let dy = f.sub(f.mul(b, f.mul(zz, z)), y);
        let hh = f.square(dx);
        let hhh = f.mul(hh, dx);
        let v = f.mul(x, hh);
        let u = f.sub(f.sub(f.square(dy), hhh), f.twice(v));
        let sum = Self(
            u,
            f.sub(f.mul(dy, f.sub(v, u)), f.mul(y, hhh)),
            f.mul(z, dx),
        );
        // Opposite points already give Z=0. Compute the equal-point
        // and identity results regardless of the accumulator's value.
        sum.select(self.double(f), dx.zero_bit() & dy.zero_bit())
            .select(Self(a, b, f.one()), z.zero_bit())
    }

    fn affine(self, f: &Field<N>) -> Affine<N> {
        let iz = f.inverse(self.2);
        let iz2 = f.square(iz);
        Affine(
            f.decode(f.mul(self.0, iz2)),
            f.decode(f.mul(self.1, f.mul(iz, iz2))),
        )
    }
}

struct Curve<const N: usize> {
    field: Field<N>,
    order: Field<N>,
    b: Num<N>,
    gx: Num<N>,
    gy: Num<N>,
}

impl<const N: usize> Curve<N> {
    fn generator(&self) -> Affine<N> {
        Affine(self.field.encode(self.gx), self.field.encode(self.gy))
    }

    // RFC 8446 §4.2.8.2. Uncompressed finite points only. Both groups
    // have prime order, so membership needs no further subgroup test.
    fn point(&self, bytes: &[u8]) -> Option<Affine<N>> {
        let xy = bytes.strip_prefix(&[4])?;
        if xy.len() != 16 * N {
            return None;
        }
        let f = &self.field;
        let (x, y) = xy.split_at(8 * N);
        let (x, y) = (Num::read(x), Num::read(y));
        if x.sub(f.m).1 == 0 || y.sub(f.m).1 == 0 {
            return None;
        }
        let (x, y) = (f.encode(x), f.encode(y));
        let rhs = f.add(f.sub(f.mul(f.square(x), x), f.triple(x)), f.encode(self.b));
        (f.square(y) == rhs).then_some(Affine(x, y))
    }

    // FIPS 186-5 §6.4.2. Only verification uses this two-scalar loop.
    // Its inputs, including both scalar bit strings, are public.
    fn verify(&self, key: &[u8], digest: &[u8], r: &[u8], s: &[u8]) -> Option<()> {
        let q = self.point(key)?;
        let n = &self.order;
        let scalar = |bytes: &[u8]| {
            let x = Num::read(bytes);
            (bytes.len() <= 8 * N && x != Num::ZERO && x.sub(n.m).1 == 1).then_some(x)
        };
        let (r, s) = (scalar(r)?, scalar(s)?);
        let z = Num::read(&digest[..digest.len().min(8 * N)]).reduce(0, n.m);
        let w = n.inverse(n.encode(s));
        // Multiplying ordinary z and r by Montgomery w cancels R.
        let u = n.mul(z, w);
        let v = n.mul(r, w);
        let g = self.generator();
        let mut acc = Point::INFINITY;
        for (a, b) in u.bits().zip(v.bits()) {
            acc = acc.double(&self.field);
            if a != 0 {
                acc = acc.add(g, &self.field);
            }
            if b != 0 {
                acc = acc.add(q, &self.field);
            }
        }
        if acc.2 == Num::ZERO {
            return None;
        }
        (acc.affine(&self.field).0.reduce(0, n.m) == r).then_some(())
    }
}

pub(super) fn verify(key: &[u8], digest: &[u8], r: &[u8], s: &[u8]) -> bool {
    match key.len() {
        65 => P256.verify(key, digest, r, s).is_some(),
        97 => P384.verify(key, digest, r, s).is_some(),
        _ => false,
    }
}

pub(super) struct Secret(Num<4>);
pub(super) struct Peer(Affine<4>);

impl Peer {
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        P256.point(bytes).map(Self)
    }
}

impl Secret {
    // Extra random bits (FIPS 186-5 A.2.1). Map 384 random bits to
    // [1,n-1] without a rejection loop or secret-dependent division.
    pub(super) fn new(seed: [u8; 48]) -> Self {
        let m = P256.order.m.sub(Num::ONE).0;
        let mut k = Num::ZERO;
        for bit in Num::<6>::read(&seed).bits() {
            k = k.add_mod(k, m);
            k = k.select(k.add_mod(Num::ONE, m), bit);
        }
        Self(k.add_mod(Num::ONE, P256.order.m))
    }

    fn multiply(&self, point: Affine<4>) -> Affine<4> {
        let f = &P256.field;
        let mut acc = Point::INFINITY;
        for bit in self.0.bits() {
            let doubled = acc.double(f);
            acc = doubled.select(doubled.add(point, f), bit);
        }
        // Nonzero scalar, validated finite point, and prime order.
        acc.affine(f)
    }

    pub(super) fn public(&self) -> [u8; 65] {
        let Affine(x, y) = self.multiply(P256.generator());
        let mut out = [4; 65];
        x.write(&mut out[1..33]);
        y.write(&mut out[33..]);
        out
    }

    pub(super) fn shared(&self, peer: Peer) -> [u8; 32] {
        let mut x = [0; 32];
        self.multiply(peer.0).0.write(&mut x);
        x
    }
}

// SP 800-186 §3.2.1.3.
const P256: Curve<4> = Curve {
    field: Field::new(Num([
        0xffffffffffffffff,
        0x00000000ffffffff,
        0x0000000000000000,
        0xffffffff00000001,
    ])),
    order: Field::new(Num([
        0xf3b9cac2fc632551,
        0xbce6faada7179e84,
        0xffffffffffffffff,
        0xffffffff00000000,
    ])),
    b: Num([
        0x3bce3c3e27d2604b,
        0x651d06b0cc53b0f6,
        0xb3ebbd55769886bc,
        0x5ac635d8aa3a93e7,
    ]),
    gx: Num([
        0xf4a13945d898c296,
        0x77037d812deb33a0,
        0xf8bce6e563a440f2,
        0x6b17d1f2e12c4247,
    ]),
    gy: Num([
        0xcbb6406837bf51f5,
        0x2bce33576b315ece,
        0x8ee7eb4a7c0f9e16,
        0x4fe342e2fe1a7f9b,
    ]),
};

// SP 800-186 §3.2.1.4.
const P384: Curve<6> = Curve {
    field: Field::new(Num([
        0x00000000ffffffff,
        0xffffffff00000000,
        0xfffffffffffffffe,
        0xffffffffffffffff,
        0xffffffffffffffff,
        0xffffffffffffffff,
    ])),
    order: Field::new(Num([
        0xecec196accc52973,
        0x581a0db248b0a77a,
        0xc7634d81f4372ddf,
        0xffffffffffffffff,
        0xffffffffffffffff,
        0xffffffffffffffff,
    ])),
    b: Num([
        0x2a85c8edd3ec2aef,
        0xc656398d8a2ed19d,
        0x0314088f5013875a,
        0x181d9c6efe814112,
        0x988e056be3f82d19,
        0xb3312fa7e23ee7e4,
    ]),
    gx: Num([
        0x3a545e3872760ab7,
        0x5502f25dbf55296c,
        0x59f741e082542a38,
        0x6e1d3b628ba79b98,
        0x8eb1c71ef320ad74,
        0xaa87ca22be8b0537,
    ]),
    gy: Num([
        0x7a431d7c90ea0e5f,
        0x0a60b1ce1d7e819d,
        0xe9da3113b5f0b8c0,
        0xf8f41dbd289a147c,
        0x5d9e98bf9292dc29,
        0x3617de4a96262c6f,
    ]),
};
