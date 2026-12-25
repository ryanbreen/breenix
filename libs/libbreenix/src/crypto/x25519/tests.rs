//! The vectors of RFC 7748, and a comparison with a slow X25519 that has other
//! digits, branches, and an inverse straight from its definition.
use super::*;

fn key(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64);
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}

/// A number modulo p in base 2^16, with its lowest digit first.
type Slow = [u64; 16];
/// p, or the number that is `less` below it.
const fn below_p(less: u64) -> Slow {
    let mut p = [0xffff; 16];
    p[0] = 0xffed - less;
    p[15] = 0x7fff;
    p
}
const fn slow_small(n: u64) -> Slow {
    let mut out = [0; 16];
    out[0] = n;
    out
}
/// The least form of a number whose digits are still too large.
fn slow_least(mut n: Slow) -> Slow {
    loop {
        let mut carry = 0;
        for digit in &mut n {
            *digit += carry;
            carry = *digit >> 16;
            *digit &= 0xffff;
        }
        if carry == 0 {
            break;
        }
        // 2^256 is 38 modulo p.
        n[0] += 38 * carry;
    }
    let p = below_p(0);
    while n.iter().rev().ge(p.iter().rev()) {
        let mut borrow = 0;
        for (digit, p) in n.iter_mut().zip(p) {
            let rest = 0x10000 + *digit - p - borrow;
            *digit = rest & 0xffff;
            borrow = 1 - (rest >> 16);
        }
    }
    n
}
fn slow_plus(a: Slow, b: Slow) -> Slow {
    slow_least(std::array::from_fn(|i| a[i] + b[i]))
}
fn slow_times(a: Slow, b: Slow) -> Slow {
    let mut wide = [0; 32];
    for (i, a) in a.iter().enumerate() {
        for (j, b) in b.iter().enumerate() {
            wide[i + j] += a * b;
        }
    }
    slow_least(std::array::from_fn(|i| wide[i] + 38 * wide[i + 16]))
}
fn slow_minus(a: Slow, b: Slow) -> Slow {
    slow_plus(a, slow_times(b, below_p(1)))
}
fn slow_decode(bytes: &[u8; 32]) -> Slow {
    std::array::from_fn(|i| u64::from(bytes[2 * i]) + 256 * u64::from(bytes[2 * i + 1]))
}
fn slow_encode(n: Slow) -> [u8; 32] {
    std::array::from_fn(|i| (n[i / 2] >> (8 * (i % 2))) as u8)
}
fn slow_bit(n: Slow, t: usize) -> bool {
    n[t / 16] >> (t % 16) & 1 == 1
}

/// The procedure of section 5, word for word but for its swaps.
fn slow_x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let k = slow_decode(&k);
    let mut u = *point;
    u[31] &= 127;
    let u = slow_least(slow_decode(&u));
    let square = |n| slow_times(n, n);
    let mut near = (slow_small(1), slow_small(0));
    let mut far = (u, slow_small(1));
    for t in (0..255).rev() {
        if slow_bit(k, t) {
            (near, far) = (far, near);
        }
        let a = slow_plus(near.0, near.1);
        let b = slow_minus(near.0, near.1);
        let e = slow_minus(square(a), square(b));
        let da = slow_times(slow_minus(far.0, far.1), a);
        let cb = slow_times(slow_plus(far.0, far.1), b);
        far = (
            square(slow_plus(da, cb)),
            slow_times(u, square(slow_minus(da, cb))),
        );
        near = (
            slow_times(square(a), square(b)),
            slow_times(
                e,
                slow_plus(square(a), slow_times(slow_least(slow_small(121_665)), e)),
            ),
        );
        if slow_bit(k, t) {
            (near, far) = (far, near);
        }
    }
    let mut inverse = slow_small(1);
    for t in (0..255).rev() {
        inverse = square(inverse);
        if slow_bit(below_p(2), t) {
            inverse = slow_times(inverse, near.1);
        }
    }
    slow_encode(slow_times(near.0, inverse))
}

/// Both functions, compared with the slow one.
fn both(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let out = x25519(scalar, point);
    assert_eq!(out, slow_x25519(scalar, point), "{scalar:x?} {point:x?}");
    out
}

#[test]
fn vectors_of_section_5_2() {
    // The second u has its highest bit set, which counts for nothing.
    for (scalar, u, out) in [
        (
            "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
            "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
        ),
        (
            "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
            "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
        ),
    ] {
        assert_eq!(both(&key(scalar), &key(u)), key(out));
    }
}

/// Section 5.2 again: each result is the next scalar, and each scalar the next
/// point.
fn rounds(count: usize) -> [u8; 32] {
    let start = key("0900000000000000000000000000000000000000000000000000000000000000");
    let step = |(k, u), _| (x25519(&k, &u), k);
    (0..count).fold((start, start), step).0
}
#[test]
fn iterated_vectors() {
    assert_eq!(
        rounds(1),
        key("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")
    );
    assert_eq!(
        rounds(1000),
        key("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51")
    );
}
#[test]
fn vectors_of_section_6_1() {
    let a = key("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let b = key("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
    let (public_a, public_b) = (x25519_basepoint(&a), x25519_basepoint(&b));
    let shared = key("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
    assert_eq!(
        public_a,
        key("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
    assert_eq!(
        public_b,
        key("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
    );
    assert_eq!(x25519(&a, &public_b), shared);
    assert_eq!(x25519(&b, &public_a), shared);
}

/// Scalars at the ends of their range, and one of each kind of run.
fn edge_scalars() -> [[u8; 32]; 6] {
    let mut one = [0; 32];
    one[0] = 8;
    let mut high = [0; 32];
    high[31] = 128;
    [[0; 32], [255; 32], [0x55; 32], [0xaa; 32], one, high]
}

#[test]
fn points_at_the_edges() {
    // 0 to 9, p - 9 to p - 1, and all from p to 2^255 - 1, which are not in
    // their least form.
    let small = (0..10).map(|n| slow_encode(slow_small(n)));
    let large = (0xffed - 9..=0xffff).map(|n| {
        let mut digits = below_p(0);
        digits[0] = n;
        slow_encode(digits)
    });
    // The slow one takes its time, so each point has one scalar in turn.
    let scalars = edge_scalars().into_iter().cycle();
    for (mut point, scalar) in small.chain(large).zip(scalars) {
        let out = both(&scalar, &point);
        point[31] |= 128;
        assert_eq!(x25519(&scalar, &point), out);
    }
}

#[test]
fn points_of_small_order_give_zero() {
    // Every scalar is a multiple of 8. On the curve that takes all the points
    // whose order divides 8 to the one at infinity: u = 0 and u = 1, of order 2
    // and 4, and the two that double to u = 1. By the formula for doubling,
    // those have (u^2 - 1)^2 = 4u (u^2 + 486662 u + 1), so that u + 1/u is
    // 2 + 2r, with r^2 = 486664. On the twist, u = -1 has order 4.
    for point in [
        slow_encode(slow_small(0)),
        slow_encode(slow_small(1)),
        key("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"),
        key("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157"),
        slow_encode(below_p(1)),
        // 0 and 1 again, as p and p + 1.
        key("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        key("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
    ] {
        for scalar in edge_scalars() {
            assert_eq!(both(&scalar, &point), [0; 32], "{point:x?}");
        }
    }
}

#[test]
fn random_keys_and_points() {
    let base = slow_encode(slow_small(9));
    for round in 0..50_u32 {
        // Noise that is the same each time, so that a failure can be repeated.
        let noise = crate::crypto::sha512::sha512(&round.to_le_bytes());
        let (scalar, point) = noise.split_at(32);
        let scalar = scalar.try_into().unwrap();
        both(&scalar, point.try_into().unwrap());
        assert_eq!(x25519_basepoint(&scalar), both(&scalar, &base));
    }
}

/// Every number whose limbs are all among these.
fn from_limbs<const N: usize>(limbs: [u64; N]) -> impl Iterator<Item = Field> {
    (0..N.pow(5)).map(move |n| Field(std::array::from_fn(|i| limbs[n / N.pow(i as u32) % N])))
}
fn slow_of(n: &Field) -> Slow {
    let mut shift = slow_small(0);
    shift[3] = 8;
    n.0.iter().rev().fold(slow_small(0), |sum, limb| {
        let digits = std::array::from_fn(|i| if i < 4 { limb >> (16 * i) & 0xffff } else { 0 });
        slow_plus(slow_times(sum, shift), digits)
    })
}
/// The largest limbs of a close and of a wide number.
const CLOSE: u64 = (1 << 51) + (1 << 25) - 1;
const WIDE: u64 = (1 << 54) - 1;

#[test]
fn limbs_at_their_bounds() {
    let check = |got: Field, want: Slow| {
        assert!(got.0.iter().all(|limb| *limb <= CLOSE), "{:x?}", got.0);
        assert_eq!(got.encode(), slow_encode(want));
    };
    let most = Field([WIDE; 5]);
    let mut last = most;
    for n in from_limbs([0, MASK, WIDE]) {
        let slow = slow_of(&n);
        check(n.squared(), slow_times(slow, slow));
        for other in [most, last] {
            check(n.times(&other), slow_times(slow, slow_of(&other)));
        }
        for factor in [9, 121_665, (1 << 17) - 1] {
            let product = slow_times(slow, slow_least(slow_small(factor)));
            let more = Field([CLOSE; 5]);
            check(n.scaled(factor, &more), slow_plus(product, slow_of(&more)));
        }
        last = n;
    }
    for n in from_limbs([0, 1, MASK, WIDE - 1, WIDE]) {
        check(n.carried(), slow_of(&n));
    }
    // Those around p and 2p are among these.
    let mut last = Field([CLOSE; 5]);
    for n in from_limbs([0, 1, MASK - 19, MASK - 18, MASK, CLOSE]) {
        let slow = slow_of(&n);
        assert_eq!(n.encode(), slow_encode(slow));
        let [sum, difference] = [n.plus(&last), n.minus(&last)];
        assert!([sum, difference]
            .iter()
            .all(|n| n.0.iter().all(|limb| *limb <= WIDE)));
        assert_eq!(slow_of(&sum), slow_plus(slow, slow_of(&last)));
        assert_eq!(slow_of(&difference), slow_minus(slow, slow_of(&last)));
        last = n;
    }
}
