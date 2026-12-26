//! Ed25519 key pairs (RFC 8032, section 5.1)
//!
//! The public key of a private one, over edwards25519, written from RFC 8032.
//! Points use extended homogeneous coordinates (X:Y:Z:T) with x = X/Z, y = Y/Z
//! and x*y = T/Z (section 5.1.4). The field arithmetic is the GF(2^255 - 19)
//! code that X25519 uses.
//!
//! Multiplication runs a fixed sequence of point operations and selects with
//! masks, so its timing does not depend on the secret scalar. Point decoding
//! handles public data only.

use super::sha512::sha512;
use super::x25519::{field_add, field_from_bytes, field_invert, field_mul, field_square, field_sub, field_to_bytes, FieldElement};

/// The base point B's encoding: y = 4/5 with x even (section 5.1).
const BASE: [u8; 32] = [
    0x58, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
];

pub const PUBLIC_KEY_LEN: usize = 32;
pub const SEED_LEN: usize = 32;

fn fe_small(value: u64) -> FieldElement {
    FieldElement::from_u64(value)
}

fn fe_neg(a: &FieldElement) -> FieldElement {
    field_sub(&FieldElement::zero(), a)
}

fn fe_eq(a: &FieldElement, b: &FieldElement) -> bool {
    field_to_bytes(a) == field_to_bytes(b)
}

fn fe_is_odd(a: &FieldElement) -> bool {
    field_to_bytes(a)[0] & 1 == 1
}

/// a^e for an exponent given as little-endian bytes. Variable time: used only
/// for constants and for decoding public points.
fn fe_pow(a: &FieldElement, exponent: &[u8; 32]) -> FieldElement {
    let mut result = FieldElement::one();
    for byte in exponent.iter().rev() {
        for bit in (0..8).rev() {
            result = field_square(&result);
            if (byte >> bit) & 1 == 1 {
                result = field_mul(&result, a);
            }
        }
    }
    result
}

/// p - 2^k for a small k, as little-endian bytes, minus `minus`: the exponents
/// (p-5)/8 = 2^252 - 3 and (p-1)/4 = 2^253 - 5 used below.
fn power_of_two_minus(bit: usize, minus: u8) -> [u8; 32] {
    let mut out = [0xffu8; 32];
    // 2^bit - 1 has `bit` low ones.
    for i in bit..256 {
        out[i / 8] &= !(1 << (i % 8));
    }
    // 2^bit - minus = (2^bit - 1) - (minus - 1).
    out[0] -= minus - 1;
    out
}

/// d = -121665 / 121666.
fn curve_d() -> FieldElement {
    field_mul(&fe_neg(&fe_small(121665)), &field_invert(&fe_small(121666)))
}

/// sqrt(-1) = 2^((p-1)/4).
fn sqrt_m1() -> FieldElement {
    fe_pow(&fe_small(2), &power_of_two_minus(253, 5))
}

#[derive(Clone, Copy)]
struct Point {
    x: FieldElement,
    y: FieldElement,
    z: FieldElement,
    t: FieldElement,
}

impl Point {
    fn identity() -> Self {
        Point { x: FieldElement::zero(), y: FieldElement::one(), z: FieldElement::one(), t: FieldElement::zero() }
    }

    /// Point addition (section 5.1.4); the formula is complete, so it also doubles.
    fn add(&self, other: &Point, d2: &FieldElement) -> Point {
        let a = field_mul(&field_sub(&self.y, &self.x), &field_sub(&other.y, &other.x));
        let b = field_mul(&field_add(&self.y, &self.x), &field_add(&other.y, &other.x));
        let c = field_mul(&field_mul(&self.t, d2), &other.t);
        let d = field_mul(&field_add(&self.z, &self.z), &other.z);
        let e = field_sub(&b, &a);
        let f = field_sub(&d, &c);
        let g = field_add(&d, &c);
        let h = field_add(&b, &a);
        Point { x: field_mul(&e, &f), y: field_mul(&g, &h), t: field_mul(&e, &h), z: field_mul(&f, &g) }
    }

    /// Replace `self` with `other` when `choose` is 1, without branching on it.
    fn select(&mut self, other: &Point, choose: u64) {
        for (mine, theirs) in [
            (&mut self.x, &other.x),
            (&mut self.y, &other.y),
            (&mut self.z, &other.z),
            (&mut self.t, &other.t),
        ] {
            mine.select(theirs, choose);
        }
    }

    /// [scalar]self, for a 256-bit little-endian scalar, with a fixed operation sequence.
    fn multiply(&self, scalar: &[u8; 32], d2: &FieldElement) -> Point {
        let mut result = Point::identity();
        for byte in scalar.iter().rev() {
            for bit in (0..8).rev() {
                result = result.add(&result, d2);
                let sum = result.add(self, d2);
                result.select(&sum, ((byte >> bit) & 1) as u64);
            }
        }
        result
    }

    /// Encoding (section 5.1.2): y with the sign of x in the top bit.
    fn encode(&self) -> [u8; 32] {
        let zinv = field_invert(&self.z);
        let x = field_mul(&self.x, &zinv);
        let y = field_mul(&self.y, &zinv);
        let mut out = field_to_bytes(&y);
        out[31] |= (fe_is_odd(&x) as u8) << 7;
        out
    }

    /// Decoding (section 5.1.3). Refuses a non-canonical y and points not on the curve.
    fn decode(bytes: &[u8; 32], d: &FieldElement) -> Option<Point> {
        let sign = bytes[31] >> 7;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7f;
        let y = field_from_bytes(&y_bytes);
        if field_to_bytes(&y) != y_bytes {
            return None;
        }
        let y2 = field_square(&y);
        let u = field_sub(&y2, &FieldElement::one());
        let v = field_add(&field_mul(d, &y2), &FieldElement::one());
        let v3 = field_mul(&field_square(&v), &v);
        let v7 = field_mul(&field_square(&v3), &v);
        let mut x = field_mul(&field_mul(&u, &v3), &fe_pow(&field_mul(&u, &v7), &power_of_two_minus(252, 3)));
        let vx2 = field_mul(&v, &field_square(&x));
        if !fe_eq(&vx2, &u) {
            if fe_eq(&vx2, &fe_neg(&u)) {
                x = field_mul(&x, &sqrt_m1());
            } else {
                return None;
            }
        }
        let zero = field_to_bytes(&x) == [0u8; 32];
        if zero && sign == 1 {
            return None;
        }
        if fe_is_odd(&x) as u8 != sign {
            x = fe_neg(&x);
        }
        Some(Point { x, y, z: FieldElement::one(), t: field_mul(&x, &y) })
    }
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// An Ed25519 private key: the 32-byte seed and what RFC 8032 derives from it.
pub struct SigningKey {
    seed: [u8; SEED_LEN],
    public: [u8; PUBLIC_KEY_LEN],
}

impl SigningKey {
    /// Derive the key from its seed (section 5.1.5).
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Self {
        let mut digest = sha512(seed);
        let mut scalar = [0u8; 32];
        scalar.copy_from_slice(&digest[..32]);
        scalar[0] &= 248;
        scalar[31] &= 127;
        scalar[31] |= 64;
        let d = curve_d();
        let d2 = field_add(&d, &d);
        let base = Point::decode(&BASE, &d).expect("the base point decodes");
        let public = base.multiply(&scalar, &d2).encode();
        for byte in digest.iter_mut().chain(scalar.iter_mut()) {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        SigningKey { seed: *seed, public }
    }

    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    pub fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.public
    }
}

impl Drop for SigningKey {
    fn drop(&mut self) {
        for byte in self.seed.iter_mut() {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    fn array<const N: usize>(text: &str) -> [u8; N] {
        hex(text).try_into().unwrap()
    }

    // RFC 8032 section 7.1, TEST 1 to TEST 3: private and public keys.
    const VECTORS: [(&str, &str); 3] = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        ),
        (
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        ),
    ];

    #[test]
    fn rfc8032_vectors_derive_the_public_key() {
        for (seed, public) in VECTORS {
            let key = SigningKey::from_seed(&array(seed));
            assert_eq!(key.public_key().to_vec(), hex(public));
        }
    }

    #[test]
    fn order_times_base_is_the_identity() {
        // The group order L = 2^252 + 27742317777372353535851937790883648493.
        let order = array("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010");
        let d = curve_d();
        let base = Point::decode(&BASE, &d).unwrap();
        assert_eq!(base.multiply(&order, &field_add(&d, &d)).encode(), Point::identity().encode());
        assert_eq!(base.encode(), BASE);
    }

    #[test]
    fn invalid_points_are_refused() {
        // y = p is not canonical; y = 2 is not on the curve.
        let mut p = [0xffu8; 32];
        p[0] = 0xed;
        p[31] = 0x7f;
        assert!(Point::decode(&p, &curve_d()).is_none());
        let mut two = [0u8; 32];
        two[0] = 2;
        assert!(Point::decode(&two, &curve_d()).is_none());
    }
}
