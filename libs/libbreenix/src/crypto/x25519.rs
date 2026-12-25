//! X25519, written from RFC 7748 and its errata, and the arithmetic modulo
//! 2^255 - 19 that `ed25519` shares. The same code as `bu-cipher` has in
//! Wonderland, with the functions on [`FieldElement`] for `ed25519`.
//!
//! No branch, index, or early exit depends on the private key or on a value
//! that comes from it. What a loop counts, and which bit it takes, is public.
//! The build's overflow checks are branches as well, but by the bounds below no
//! input can make one of them fire.
#[cfg(test)]
mod tests;

/// The bits of a limb.
const BITS: u32 = 51;
const MASK: u64 = (1 << BITS) - 1;

/// An integer modulo p = 2^255 - 19. The limbs l0 to l4 stand for
///
/// ```text
/// l0 + 2^51 l1 + 2^102 l2 + 2^153 l3 + 2^204 l4
/// ```
///
/// A limb may be larger than 51 bits, so that sums can wait for their carries.
/// Each function says what it takes and what it gives, in these terms:
///
/// - a *close* number has limbs below 2^51 + 2^25;
/// - a *wide* number has limbs below 2^54.
///
/// The limb after l4 would stand for 2^255, which is 19 modulo p. So what
/// passes the top comes back at the bottom, times 19.
#[derive(Clone, Copy, Debug)]
struct Field([u64; 5]);

const ZERO: Field = Field([0; 5]);
const ONE: Field = Field([1, 0, 0, 0, 0]);

fn product(a: u64, b: u64) -> u128 {
    u128::from(a) * u128::from(b)
}

impl Field {
    /// The decoding of section 5, which ignores the highest bit. The numbers
    /// from p to 2^255 - 1 need no care here: they are close like the others,
    /// and only `encode` has to know the least form of a number.
    fn decode(bytes: &[u8; 32]) -> Self {
        let mut words = [0; 4];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(8)) {
            *word = chunk.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b));
        }
        let [a, b, c, d] = words;
        // The limbs start at the bits 0, 51, 102 = 64 + 38, 153 = 128 + 25,
        // and 204 = 192 + 12. The last one ends at bit 254.
        Self([
            a & MASK,
            (a >> 51 | b << 13) & MASK,
            (b >> 38 | c << 26) & MASK,
            (c >> 25 | d << 39) & MASK,
            d >> 12 & MASK,
        ])
    }

    /// The least form of a close number, as section 5 encodes it.
    fn encode(self) -> [u8; 32] {
        let mut l = self.0;
        // The number n is below 2^255 + 2^230, and so below 2p. The least form
        // is n - qp, where q is 1 if n >= p, and 0 otherwise. As n >= p means
        // n + 19 >= 2^255, q is the carry out of the top limb of n + 19. Each
        // sum here is below 2^52.
        let q = l.iter().fold(19, |carry, limb| (limb + carry) >> BITS);
        // n - qp is n + 19q - 2^255 q, and the last part is the carry out of
        // the top limb, which is dropped.
        let mut carry = 19 * q;
        for limb in &mut l {
            let sum = *limb + carry;
            *limb = sum & MASK;
            carry = sum >> BITS;
        }
        // The limbs have 51 bits each now, so the parts of a word do not
        // overlap, and the highest bit of the last word is 0.
        let words = [
            l[0] | l[1] << 51,
            l[1] >> 13 | l[2] << 38,
            l[2] >> 26 | l[3] << 25,
            l[3] >> 39 | l[4] << 12,
        ];
        let mut out = [0; 32];
        for (chunk, word) in out.chunks_exact_mut(8).zip(words) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    /// The sum of two close numbers. Its limbs are below 2^52 + 2^26, so it is
    /// wide.
    #[inline(always)]
    fn plus(&self, other: &Self) -> Self {
        let (a, b) = (&self.0, &other.0);
        Self(core::array::from_fn(|i| a[i] + b[i]))
    }

    /// The difference of two close numbers. It has 2p added, whose limbs can be
    /// written as 2^52 - 38 and four times 2^52 - 2. Each is more than the limb
    /// of a close number, so nothing goes below 0. The limbs of the result are
    /// below 2^51 + 2^25 + 2^52 < 2^53, so it is wide.
    #[inline(always)]
    fn minus(&self, other: &Self) -> Self {
        const TWICE: [u64; 5] = [2 * (MASK - 18), 2 * MASK, 2 * MASK, 2 * MASK, 2 * MASK];
        let (a, b) = (&self.0, &other.0);
        Self(core::array::from_fn(|i| a[i] + TWICE[i] - b[i]))
    }

    /// The product of two wide numbers, which is close.
    ///
    /// Column k has the products a_i b_j with i + j = k, and 19 times those
    /// with i + j = k + 5, which stand for 2^255 times as much. A factor of 19
    /// goes to b first: 19 b_j < 2^59 fits its word.
    #[inline(always)]
    fn times(&self, other: &Self) -> Self {
        let [a0, a1, a2, a3, a4] = self.0;
        let [b0, b1, b2, b3, b4] = other.0;
        let [c1, c2, c3, c4] = [19 * b1, 19 * b2, 19 * b3, 19 * b4];
        let m = product;
        Self::settle([
            m(a0, b0) + m(a1, c4) + m(a2, c3) + m(a3, c2) + m(a4, c1),
            m(a0, b1) + m(a1, b0) + m(a2, c4) + m(a3, c3) + m(a4, c2),
            m(a0, b2) + m(a1, b1) + m(a2, b0) + m(a3, c4) + m(a4, c3),
            m(a0, b3) + m(a1, b2) + m(a2, b1) + m(a3, b0) + m(a4, c4),
            m(a0, b4) + m(a1, b3) + m(a2, b2) + m(a3, b1) + m(a4, b0),
        ])
    }

    /// The square of a wide number, which is close. The columns are those of
    /// `times`, with equal products taken once and doubled. A factor of 2 goes
    /// to one side, and one of 19 to the other: 2 a_i < 2^55, and
    /// 19 a_i < 2^59.
    #[inline(always)]
    fn squared(&self) -> Self {
        let [a0, a1, a2, a3, a4] = self.0;
        let [d0, d1, d2, d3] = [2 * a0, 2 * a1, 2 * a2, 2 * a3];
        let [c3, c4] = [19 * a3, 19 * a4];
        let m = product;
        Self::settle([
            m(a0, a0) + m(d1, c4) + m(d2, c3),
            m(d0, a1) + m(d2, c4) + m(a3, c3),
            m(d0, a2) + m(a1, a1) + m(d3, c4),
            m(d0, a3) + m(d1, a2) + m(a4, c4),
            m(d0, a4) + m(d1, a3) + m(a2, a2),
        ])
    }

    /// The carries of a product of wide numbers. The result is close.
    ///
    /// A product of two limbs is below 2^108. Column k has k + 1 plain ones,
    /// and 4 - k that count 19 times. That makes at most 77, 59, 41, 23, and 5
    /// times 2^108.
    ///
    /// - Every column is below 77 * 2^108 before its carry comes, and below
    ///   2^115 with it. So every carry is below 2^64 and fits a word.
    /// - The carry out of column 3 is below 2^64, so column 4 is below
    ///   5 * 2^108 + 2^64, and its own carry is below 5 * 2^57 + 2^13. That
    ///   times 19 is below 96 * 2^57, and with the 51 bits of limb 0 added it
    ///   is still below 2^64.
    /// - The last carry, from limb 0 to limb 1, is therefore below 2^13. Limb 1
    ///   ends below 2^51 + 2^13, and the others below 2^51.
    #[inline(always)]
    fn settle(columns: [u128; 5]) -> Self {
        let [c0, mut c1, mut c2, mut c3, mut c4] = columns;
        let low = |column: u128| column as u64 & MASK;
        let high = |column: u128| (column >> BITS) as u64;
        c1 += u128::from(high(c0));
        c2 += u128::from(high(c1));
        c3 += u128::from(high(c2));
        c4 += u128::from(high(c3));
        let first = low(c0) + 19 * high(c4);
        Self([
            first & MASK,
            low(c1) + (first >> BITS),
            low(c2),
            low(c3),
            low(c4),
        ])
    }

    /// A small multiple of a wide number, plus a close one. The factor is below
    /// 2^17. The result is close.
    ///
    /// Each column is below 2^71 + 2^52 and the carry that comes to it. So the
    /// carries are below 2^20 + 2, and 19 times the last one is below 2^25.
    #[inline(always)]
    fn scaled(&self, factor: u64, more: &Self) -> Self {
        let mut carry = 0;
        let mut out = [0; 5];
        for ((out, limb), more) in out.iter_mut().zip(self.0).zip(more.0) {
            let column = product(limb, factor) + u128::from(more + carry);
            *out = column as u64 & MASK;
            carry = (column >> BITS) as u64;
        }
        out[0] += 19 * carry;
        Self(out)
    }

    /// The same number, close, from a wide one. Each carry is at most
    /// 2^3, so the lowest limb ends below 2^51 + 19 * 2^4, and the others are
    /// below 2^51.
    #[inline(always)]
    fn carried(&self) -> Self {
        let mut carry = 0;
        let mut out = self.0;
        for limb in &mut out {
            let sum = *limb + carry;
            *limb = sum & MASK;
            carry = sum >> BITS;
        }
        out[0] += 19 * carry;
        Self(out)
    }

    /// The square of the square, and so on, `times` times.
    fn squarings(&self, times: usize) -> Self {
        (0..times).fold(*self, |n, _| n.squared())
    }

    /// n^(p - 2), which is 1 / n, and 0 for 0. It takes and gives a close
    /// number.
    ///
    /// The exponent is 2^255 - 21 = 2^5 (2^250 - 1) + 11. If x is n^(2^i - 1)
    /// and y is n^(2^j - 1), then n^(2^(i + j) - 1) is y times x after j more
    /// squarings, which is how the run of 250 ones grows.
    fn inverse(&self) -> Self {
        let join = |x: &Self, j: usize, y: &Self| x.squarings(j).times(y);
        let two = self.squared();
        let nine = join(&two, 2, self);
        let eleven = nine.times(&two);
        // 31 = 2 * 11 + 9
        let ones5 = join(&eleven, 1, &nine);
        let ones10 = join(&ones5, 5, &ones5);
        let ones20 = join(&ones10, 10, &ones10);
        let ones40 = join(&ones20, 20, &ones20);
        let ones50 = join(&ones40, 10, &ones10);
        let ones100 = join(&ones50, 50, &ones50);
        let ones200 = join(&ones100, 100, &ones100);
        let ones250 = join(&ones200, 50, &ones50);
        join(&ones250, 5, &eleven)
    }
}

/// Exchange two numbers if the mask is all ones, and not if it is 0.
#[inline(always)]
fn swap(mask: u64, a: &mut Field, b: &mut Field) {
    for (a, b) in a.0.iter_mut().zip(&mut b.0) {
        let change = mask & (*a ^ *b);
        *a ^= change;
        *b ^= change;
    }
}

/// The ladder of section 5, whose names for the values these are. `u` is the
/// close number of the point, and `by_u` multiplies a close number by it and
/// gives a close one.
#[inline(always)]
fn ladder(scalar: &[u8; 32], u: Field, by_u: impl Fn(&Field) -> Field) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] = k[31] & 127 | 64;
    // These four are close before and after every step.
    let [mut x2, mut z2, mut x3, mut z3] = [ONE, ZERO, u, ONE];
    let mut swapped = 0;
    for t in (0..255).rev() {
        let bit = u64::from(k[t / 8] >> (t % 8) & 1);
        // Keep the mask opaque, so that the optimizer cannot make a branch of it.
        let mask = core::hint::black_box((swapped ^ bit).wrapping_neg());
        swap(mask, &mut x2, &mut x3);
        swap(mask, &mut z2, &mut z3);
        swapped = bit;

        let (a, b) = (x2.plus(&z2), x2.minus(&z2));
        let (c, d) = (x3.plus(&z3), x3.minus(&z3));
        let (aa, bb) = (a.squared(), b.squared());
        let (da, cb) = (d.times(&a), c.times(&b));
        let e = aa.minus(&bb);
        x3 = da.plus(&cb).squared();
        z3 = by_u(&da.minus(&cb).squared());
        x2 = aa.times(&bb);
        // a24 is (486662 - 2) / 4.
        z2 = e.times(&e.scaled(121_665, &aa));
    }
    // The lowest bit of k is 0, so the last step leaves nothing to exchange.
    let mut inverse = z2.inverse();
    let out = x2.times(&inverse).encode();
    wipe(&mut k);
    for own in [&mut x2, &mut z2, &mut x3, &mut z3, &mut inverse] {
        wipe(&mut own.0);
    }
    out
}

/// Overwrite secret numbers with 0, which the compiler may not leave out.
fn wipe<T: Default>(secret: &mut [T]) {
    for part in secret {
        // SAFETY: the reference is valid for a write, and an integer needs no
        // drop.
        unsafe { core::ptr::write_volatile(part, T::default()) };
    }
}

/// X25519 of a private key and the other side's public key. Every 32 bytes are
/// good for either. The result is 0 for a point of small order (section 6.1),
/// which the caller has to refuse.
pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let u = Field::decode(point);
    ladder(scalar, u, |n| n.times(&u))
}

/// The public key of a private key: X25519 with the base point, whose u is 9
/// (section 4.1).
pub fn x25519_basepoint(scalar: &[u8; 32]) -> [u8; 32] {
    let u = Field([9, 0, 0, 0, 0]);
    ladder(scalar, u, |n| n.scaled(9, &ZERO))
}

/// An integer modulo 2^255 - 19 for `ed25519`. It is always close, so the
/// functions below take each other's results in any order.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldElement(Field);

impl FieldElement {
    pub(crate) fn zero() -> FieldElement {
        FieldElement(ZERO)
    }

    pub(crate) fn one() -> FieldElement {
        FieldElement(ONE)
    }

    pub(crate) fn from_u64(value: u64) -> FieldElement {
        FieldElement(Field([value & MASK, value >> BITS, 0, 0, 0]))
    }

    /// Become `other` if `choose` is 1, and stay the same if it is 0, without
    /// a branch on it.
    pub(crate) fn select(&mut self, other: &FieldElement, choose: u64) {
        let mask = core::hint::black_box(choose.wrapping_neg());
        for (mine, theirs) in self.0 .0.iter_mut().zip(other.0 .0) {
            *mine ^= mask & (*mine ^ theirs);
        }
    }
}

pub(crate) fn field_add(a: &FieldElement, b: &FieldElement) -> FieldElement {
    FieldElement(a.0.plus(&b.0).carried())
}

pub(crate) fn field_sub(a: &FieldElement, b: &FieldElement) -> FieldElement {
    FieldElement(a.0.minus(&b.0).carried())
}

pub(crate) fn field_mul(a: &FieldElement, b: &FieldElement) -> FieldElement {
    FieldElement(a.0.times(&b.0))
}

pub(crate) fn field_square(a: &FieldElement) -> FieldElement {
    FieldElement(a.0.squared())
}

/// 1 / a, and 0 for 0.
pub(crate) fn field_invert(a: &FieldElement) -> FieldElement {
    FieldElement(a.0.inverse())
}

/// The number of 32 bytes, the lowest first. The highest bit is ignored.
pub(crate) fn field_from_bytes(bytes: &[u8; 32]) -> FieldElement {
    FieldElement(Field::decode(bytes))
}

/// The least form, which is the same for equal numbers.
pub(crate) fn field_to_bytes(a: &FieldElement) -> [u8; 32] {
    a.0.encode()
}

#[cfg(test)]
mod field_tests {
    use super::*;

    /// Parse a hex string into a 32-byte array (little-endian as given).
    fn hex_to_bytes(hex: &str) -> [u8; 32] {
        let mut bytes = [0u8; 32];
        for i in 0..32 {
            let hi = hex_digit(hex.as_bytes()[2 * i]);
            let lo = hex_digit(hex.as_bytes()[2 * i + 1]);
            bytes[i] = (hi << 4) | lo;
        }
        bytes
    }

    fn hex_digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("invalid hex digit"),
        }
    }

    fn bytes_to_hex(bytes: &[u8; 32]) -> String {
        let mut s = String::with_capacity(64);
        for b in bytes {
            s.push_str(&format!("{:02x}", b));
        }
        s
    }

    #[test]
    fn test_fe_roundtrip() {
        // Test that encoding then decoding a field element is the identity
        let bytes: [u8; 32] = [
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0,
        ];
        let fe = field_from_bytes(&bytes);
        let out = field_to_bytes(&fe);
        assert_eq!(bytes, out);
    }

    #[test]
    fn test_fe_zero_roundtrip() {
        let bytes = [0u8; 32];
        let fe = field_from_bytes(&bytes);
        let out = field_to_bytes(&fe);
        assert_eq!(bytes, out);
    }

    #[test]
    fn test_fe_add_sub() {
        let a = FieldElement::one();
        let b = FieldElement::one();
        let sum = field_add(&a, &b);
        let diff = field_sub(&sum, &b);
        let out = field_to_bytes(&diff);
        let expected = field_to_bytes(&a);
        assert_eq!(out, expected);
    }

    #[test]
    fn test_fe_mul_identity() {
        // a * 1 = a
        let a = field_from_bytes(&hex_to_bytes(
            "393000000000904908000000c0d90a000000009cad0000000050230800000000",
        ));
        let one = FieldElement::one();
        let product = field_mul(&a, &one);
        assert_eq!(field_to_bytes(&product), field_to_bytes(&a));
    }

    #[test]
    fn test_fe_inv() {
        // a * a^(-1) = 1
        let a = field_from_bytes(&hex_to_bytes(
            "393000000000904908000000c0d90a000000009cad0000000050230800000000",
        ));
        let a_inv = field_invert(&a);
        let product = field_mul(&a, &a_inv);
        let out = field_to_bytes(&product);
        let one = field_to_bytes(&FieldElement::one());
        assert_eq!(out, one);
    }

    #[test]
    fn test_fe_sq_vs_mul() {
        // a^2 should equal a * a
        let a = field_from_bytes(&hex_to_bytes(
            "393000000000904908000000c0d90a000000009cad0000000050230800000000",
        ));
        let sq = field_square(&a);
        let mul = field_mul(&a, &a);
        assert_eq!(field_to_bytes(&sq), field_to_bytes(&mul));
    }

    #[test]
    fn test_rfc7748_vector_1() {
        let scalar = hex_to_bytes(
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
        );
        let u_coord = hex_to_bytes(
            "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
        );
        let expected = hex_to_bytes(
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
        );

        let result = x25519(&scalar, &u_coord);
        assert_eq!(
            bytes_to_hex(&result),
            bytes_to_hex(&expected),
            "RFC 7748 test vector 1 failed"
        );
    }

    #[test]
    fn test_rfc7748_vector_2() {
        let scalar = hex_to_bytes(
            "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
        );
        let u_coord = hex_to_bytes(
            "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
        );
        let expected = hex_to_bytes(
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
        );

        let result = x25519(&scalar, &u_coord);
        assert_eq!(
            bytes_to_hex(&result),
            bytes_to_hex(&expected),
            "RFC 7748 test vector 2 failed"
        );
    }

    #[test]
    fn test_basepoint() {
        // Test that x25519_basepoint produces the same result as x25519 with point=9
        let scalar = hex_to_bytes(
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
        );
        let mut basepoint = [0u8; 32];
        basepoint[0] = 9;

        let r1 = x25519(&scalar, &basepoint);
        let r2 = x25519_basepoint(&scalar);
        assert_eq!(r1, r2, "basepoint helper should match x25519 with point=9");
    }

    #[test]
    fn test_rfc7748_iterated_1() {
        // RFC 7748 Section 5.2: After 1 iteration
        let mut k = [0u8; 32];
        k[0] = 9;
        let mut u = [0u8; 32];
        u[0] = 9;

        let result = x25519(&k, &u);

        let expected = hex_to_bytes(
            "422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079",
        );
        assert_eq!(
            bytes_to_hex(&result),
            bytes_to_hex(&expected),
            "RFC 7748 iterated test (1 iteration) failed"
        );
    }

    #[test]
    fn test_rfc7748_iterated_1000() {
        // RFC 7748 Section 5.2: After 1000 iterations
        let mut k = [0u8; 32];
        k[0] = 9;
        let mut u = [0u8; 32];
        u[0] = 9;

        for _ in 0..1000 {
            let new_k = x25519(&k, &u);
            u = k;
            k = new_k;
        }

        let expected = hex_to_bytes(
            "684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51",
        );
        assert_eq!(
            bytes_to_hex(&k),
            bytes_to_hex(&expected),
            "RFC 7748 iterated test (1000 iterations) failed"
        );
    }
}
