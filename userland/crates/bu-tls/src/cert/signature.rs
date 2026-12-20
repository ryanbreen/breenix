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
                let Some((r, s)) = ecdsa_signature(signature) else {
                    return false;
                };
                crate::ec::verify(key, &hash(bits, &[message]), r, s)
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

fn ecdsa_signature(sig: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut seq = Der::sequence(sig)?;
    let pair = (seq.integer()?, seq.integer()?);
    seq.end()?;
    Some(pair)
}
