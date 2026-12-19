//! Public-key verification only. All scalars, points, and exponents in this
//! module are public. The variable-time arithmetic must never handle secrets.
use super::der::Der;
use crate::ct_eq;

#[derive(Clone, Copy)]
pub(super) enum Algorithm {
    Ec(usize),
    Pss(usize),
    Pkcs1(usize),
}

pub(super) enum Key<'a> {
    Ec(&'a [u8]),
    Rsa(&'a [u8], u32),
}

fn hash(bits: usize, parts: &[&[u8]]) -> Vec<u8> {
    let mut h = bu_hash::new("sha2", Some(bits)).unwrap();
    for part in parts {
        h.update(part);
    }
    h.finish()
}

impl Key<'_> {
    pub(super) fn verifies(&self, algorithm: Algorithm, message: &[u8], signature: &[u8]) -> bool {
        match (self, algorithm) {
            (Self::Ec(key), Algorithm::Ec(bits)) => {
                ecdsa(key, &hash(bits, &[message]), signature).is_some()
            }
            (Self::Rsa(n, e), Algorithm::Pss(bits)) => rsa(n, *e, message, signature, bits, true),
            (Self::Rsa(n, e), Algorithm::Pkcs1(bits)) => {
                rsa(n, *e, message, signature, bits, false)
            }
            _ => false,
        }
    }
}

// Fixed-width big-endian words so the derived comparison is numeric.
// add_mod receives two reduced operands, so only one subtraction is needed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Uint<const N: usize>([u64; N]);
impl<const N: usize> Uint<N> {
    const ZERO: Self = Self([0; N]);
    fn from_bytes(bytes: &[u8]) -> Self {
        let mut out = Self::ZERO;
        for (dest, src) in out.0.iter_mut().rev().zip(bytes.rchunks(8)) {
            *dest = src.iter().fold(0u64, |x, &b| (x << 8) | u64::from(b));
        }
        out
    }
    fn wrapping_sub(mut self, other: Self) -> Self {
        let mut borrow = false;
        for i in (0..N).rev() {
            let (word, b1) = self.0[i].overflowing_sub(other.0[i]);
            let (word, b2) = word.overflowing_sub(u64::from(borrow));
            borrow = b1 || b2;
            self.0[i] = word;
        }
        self
    }
    fn add_mod(mut self, rhs: Self, m: Self) -> Self {
        let mut carry = false;
        for i in (0..N).rev() {
            let (word, c1) = self.0[i].overflowing_add(rhs.0[i]);
            let (word, c2) = word.overflowing_add(u64::from(carry));
            carry = c1 || c2;
            self.0[i] = word;
        }
        if carry || self >= m {
            self.wrapping_sub(m)
        } else {
            self
        }
    }
    fn bits(&self) -> impl Iterator<Item = bool> + '_ {
        self.0
            .iter()
            .flat_map(|x| (0..64).rev().map(move |bit| (x >> bit) & 1 != 0))
            .skip_while(|bit| !*bit)
    }
    fn mul_mod(self, rhs: Self, m: Self) -> Self {
        let mut r = Self::ZERO;
        for bit in rhs.bits() {
            r = r.add_mod(r, m);
            if bit {
                r = r.add_mod(self, m);
            }
        }
        r
    }
    fn pow(self, exp: Self, m: Self) -> Self {
        let mut r = Self::from_bytes(&[1]);
        for bit in exp.bits() {
            r = r.mul_mod(r, m);
            if bit {
                r = r.mul_mod(self, m);
            }
        }
        r
    }
}

// RFC 8017 §§5.2.2 and 8. Bound both the public exponent and modulus.
fn rsa(n: &[u8], e: u32, message: &[u8], sig: &[u8], bits: usize, pss: bool) -> bool {
    if !(256..=1024).contains(&n.len())
        || sig.len() != n.len()
        || sig >= n
        || n[n.len() - 1] & 1 == 0
        || e < 3
        || e & 1 == 0
    {
        return false;
    }
    let nbits = 8 * n.len() - n[0].leading_zeros() as usize;
    if nbits < 2048 {
        return false;
    }
    fn recover<const N: usize>(sig: &[u8], e: u32, n: &[u8]) -> Vec<u8> {
        let value =
            Uint::<N>::from_bytes(sig).pow(Uint::from_bytes(&e.to_be_bytes()), Uint::from_bytes(n));
        value
            .0
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .skip(8 * N - n.len())
            .collect()
    }
    let em = match n.len() {
        256 => recover::<32>(sig, e, n),
        ..=512 => recover::<64>(sig, e, n),
        _ => recover::<128>(sig, e, n),
    };
    let digest = hash(bits, &[message]);
    if pss {
        return verify_pss(&em, nbits - 1, bits, &digest);
    }
    // RFC 8017 §9.2. Reconstruct the entire DigestInfo and padding.
    let oid = match bits {
        256 => 1,
        384 => 2,
        512 => 3,
        _ => return false,
    };
    let len = digest.len() as u8;
    let mut want = vec![0xff; em.len() - 20 - digest.len()];
    want[..2].copy_from_slice(&[0, 1]);
    want.extend([
        0,
        0x30,
        17 + len,
        0x30,
        13,
        6,
        9,
        0x60,
        0x86,
        0x48,
        1,
        0x65,
        3,
        4,
        2,
        oid,
        5,
        0,
        4,
        len,
    ]);
    want.extend(digest);
    ct_eq(&em, &want)
}

// RFC 8017 §§9.1.2 and B.2.1, TLS's digest-sized salt and matching MGF1.
fn verify_pss(em: &[u8], em_bits: usize, bits: usize, digest: &[u8]) -> bool {
    let n = em_bits.div_ceil(8);
    let (prefix, em) = em.split_at(em.len() - n);
    let mask = 0xffu8 >> (8 * n - em_bits);
    if prefix.iter().any(|&x| x != 0) || em[n - 1] != 0xbc || em[0] & !mask != 0 {
        return false;
    }
    let (masked, h) = em[..n - 1].split_at(n - 1 - digest.len());
    let mut db = masked.to_vec();
    for (i, block) in db.chunks_mut(digest.len()).enumerate() {
        let pad = hash(bits, &[h, &(i as u32).to_be_bytes()]);
        for (byte, mask) in block.iter_mut().zip(pad) {
            *byte ^= mask;
        }
    }
    db[0] &= mask;
    let sep = db.len() - digest.len() - 1;
    db[sep] == 1
        && db[..sep].iter().all(|&x| x == 0)
        && ct_eq(&hash(bits, &[&[0; 8], digest, &db[sep + 1..]]), h)
}

type Scalar = Uint<4>;
// NIST SP 800-186 §3.2.1.3.
const P: Scalar = Uint([
    0xffffffff00000001,
    0,
    0x00000000ffffffff,
    0xffffffffffffffff,
]);
const ORDER: Scalar = Uint([
    0xffffffff00000000,
    0xffffffffffffffff,
    0xbce6faada7179e84,
    0xf3b9cac2fc632551,
]);
const B: Scalar = Uint([
    0x5ac635d8aa3a93e7,
    0xb3ebbd55769886bc,
    0x651d06b0cc53b0f6,
    0x3bce3c3e27d2604b,
]);
const G: (Scalar, Scalar) = (
    Uint([
        0x6b17d1f2e12c4247,
        0xf8bce6e563a440f2,
        0x77037d812deb33a0,
        0xf4a13945d898c296,
    ]),
    Uint([
        0x4fe342e2fe1a7f9b,
        0x8ee7eb4a7c0f9e16,
        0x2bce33576b315ece,
        0xcbb6406837bf51f5,
    ]),
);
impl Scalar {
    fn plus(self, b: Self) -> Self {
        self.add_mod(b, P)
    }
    fn minus(self, b: Self) -> Self {
        if self >= b {
            self.wrapping_sub(b)
        } else {
            P.wrapping_sub(b.wrapping_sub(self))
        }
    }
    fn times(self, b: Self) -> Self {
        self.mul_mod(b, P)
    }
    fn square(self) -> Self {
        self.times(self)
    }
    fn twice(self) -> Self {
        self.plus(self)
    }
    fn triple(self) -> Self {
        self.twice().plus(self)
    }
    fn inverse(self, m: Self) -> Self {
        self.pow(m.wrapping_sub(Self::from_bytes(&[2])), m)
    }
}

// Jacobian coordinates (X/Z²,Y/Z³). Z=0 encodes the point at infinity.
#[derive(Clone, Copy)]
struct Point(Scalar, Scalar, Scalar);
impl Point {
    const INFINITY: Self = Self(Scalar::ZERO, Scalar::ZERO, Scalar::ZERO);
    fn double(self) -> Self {
        let Self(x, y, z) = self;
        let zz = z.square();
        let yy = y.square();
        let m = x.minus(zz).times(x.plus(zz)).triple();
        let s = x.times(yy).twice().twice();
        let u = m.square().minus(s.twice());
        Self(
            u,
            m.times(s.minus(u))
                .minus(yy.square().twice().twice().twice()),
            y.times(z).twice(),
        )
    }
    fn add(self, (a, b): (Scalar, Scalar)) -> Self {
        let Self(x, y, z) = self;
        if z == Scalar::ZERO {
            return Self(a, b, Scalar::from_bytes(&[1]));
        }
        let zz = z.square();
        let dx = a.times(zz).minus(x);
        let dy = b.times(zz.times(z)).minus(y);
        if dx == Scalar::ZERO {
            return if dy == Scalar::ZERO {
                self.double()
            } else {
                Self::INFINITY
            };
        }
        let hh = dx.square();
        let hhh = hh.times(dx);
        let v = x.times(hh);
        let u = dy.square().minus(hhh).minus(v.twice());
        Self(u, dy.times(v.minus(u)).minus(y.times(hhh)), z.times(dx))
    }
}

// FIPS 186-5 §6.4.2. P-256's cofactor is one.
fn ecdsa(key: &[u8], digest: &[u8], sig: &[u8]) -> Option<()> {
    if key.len() != 65 || key[0] != 4 {
        return None;
    }
    let x = Scalar::from_bytes(&key[1..33]);
    let y = Scalar::from_bytes(&key[33..]);
    if x >= P || y >= P || y.square() != x.square().times(x).minus(x.triple()).plus(B) {
        return None;
    }
    let mut seq = Der::sequence(sig)?;
    let mut scalar = || {
        let bytes = seq.integer()?;
        let v = Scalar::from_bytes(bytes);
        (bytes.len() <= 32 && v != Scalar::ZERO && v < ORDER).then_some(v)
    };
    let (r, s) = (scalar()?, scalar()?);
    seq.end()?;
    let w = s.inverse(ORDER);
    let u = w.mul_mod(Scalar::from_bytes(&digest[..32]), ORDER);
    let v = w.mul_mod(r, ORDER);
    let mut acc = Point::INFINITY;
    for (a, b) in u.0.iter().zip(v.0) {
        for i in (0..64).rev() {
            acc = acc.double();
            if a >> i & 1 != 0 {
                acc = acc.add(G);
            }
            if b >> i & 1 != 0 {
                acc = acc.add((x, y));
            }
        }
    }
    if acc.2 == Scalar::ZERO {
        return None;
    }
    let result = acc.0.times(acc.2.inverse(P).square());
    (result == r || (result >= ORDER && result.wrapping_sub(ORDER) == r)).then_some(())
}
