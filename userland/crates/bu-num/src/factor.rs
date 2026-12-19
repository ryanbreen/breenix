//! Integer factorization: trial division, then Pollard's rho.
//!
//! Knuth, TAOCP volume 2, section 4.5.4: Algorithm A (division), Algorithm P
//! (the strong probable prime test), and Algorithm B (rho). The rho method is
//! J. Pollard, "A Monte Carlo Method for Factorization" (BIT 15, 1975), with
//! the cycle finding and the batched gcd of R. Brent, "An Improved Monte Carlo
//! Factorization Algorithm" (BIT 20, 1980).
use super::modulus::{is_zero, strip_twos, Limbs, Modulus};
use super::{Error, Nat, Number};

impl Number {
    /// Prime factors in ascending order, with multiplicity. 0 and 1
    /// have empty lists, as in factor. Accept integral values at any scale.
    ///
    /// Primality is proven below 3317044064679887385961981. Above it a factor
    /// has passed the Baillie-PSW test, which has no known counterexample.
    pub fn factors(&self) -> Result<Vec<Self>, Error> {
        if self.negative || self.mag.0.iter().take(self.scale).any(|&d| d != 0) {
            return Err(Error::NotNatural);
        }
        let mut factors = split(self.mag.drop_digits(self.scale));
        factors.sort_unstable();
        Ok(factors
            .into_iter()
            .map(|x| Self::new(false, x, 0))
            .collect())
    }
}

fn to_limbs(n: &Nat) -> Vec<u64> {
    let mut limbs = Vec::new();
    for digits in n.0.rchunks(18) {
        let base = 10u64.pow(digits.len() as u32);
        let mut carry = digits
            .iter()
            .rev()
            .fold(0, |x, &digit| x * 10 + u64::from(digit));
        for limb in &mut limbs {
            let x = u128::from(*limb) * u128::from(base) + u128::from(carry);
            *limb = x as u64;
            carry = (x >> 64) as u64;
        }
        if carry != 0 {
            limbs.push(carry);
        }
    }
    limbs
}
fn to_nat(mut limbs: Vec<u64>) -> Nat {
    let mut digits = Vec::new();
    while !limbs.is_empty() {
        let mut rest = divide(&mut limbs, 1_000_000_000);
        for _ in 0..9 {
            digits.push((rest % 10) as u8);
            rest /= 10;
        }
    }
    Nat::new(digits)
}
/// Divide in place, drop leading zero limbs, and return the remainder.
fn divide(limbs: &mut Vec<u64>, divisor: u32) -> u32 {
    let divisor = u64::from(divisor);
    let mut rest = 0;
    for limb in limbs.iter_mut().rev() {
        let high = (rest << 32) | (*limb >> 32);
        let low = ((high % divisor) << 32) | (*limb & 0xffff_ffff);
        *limb = ((high / divisor) << 32) | (low / divisor);
        rest = low % divisor;
    }
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    rest as u32
}
fn remainder(limbs: &[u64], divisor: u32) -> u32 {
    let divisor = u64::from(divisor);
    let rest = limbs.iter().rev().fold(0, |rest, limb| {
        let high = ((rest << 32) | (limb >> 32)) % divisor;
        ((high << 32) | (limb & 0xffff_ffff)) % divisor
    });
    rest as u32
}

/// Trial division stops here. Any larger factor is left to rho.
const TRIAL: u32 = 1 << 12;

fn split(n: Nat) -> Vec<Nat> {
    let mut factors = Vec::new();
    let mut limbs = to_limbs(&n);
    if limbs.is_empty() {
        return factors;
    }
    for divisor in std::iter::once(2).chain((3..TRIAL).step_by(2)) {
        while remainder(&limbs, divisor) == 0 {
            divide(&mut limbs, divisor);
            factors.push(Nat::small(divisor));
        }
        if limbs.len() == 1 && limbs[0] < u64::from(divisor).pow(2) {
            break;
        }
    }
    let mut pending = vec![limbs];
    while let Some(n) = pending.pop() {
        if n == [1] {
            continue;
        }
        let Some(divisor) = divisor(&n) else {
            factors.push(to_nat(n));
            continue;
        };
        let other = to_nat(n).div_rem(&to_nat(divisor.clone())).0;
        pending.push(to_limbs(&other));
        pending.push(divisor);
    }
    factors
}

/// A proper divisor, or None for a prime. The number is odd, above 1, and
/// free of factors below the trial limit.
fn divisor(n: &[u64]) -> Option<Vec<u64>> {
    if n.len() == 1 && n[0] < u64::from(TRIAL).pow(2) {
        return None;
    }
    match n.len() {
        1 => proper::<[u64; 1]>(n),
        2 => proper::<[u64; 2]>(n),
        3 => proper::<[u64; 3]>(n),
        4 => proper::<[u64; 4]>(n),
        _ => proper::<Vec<u64>>(n),
    }
}
fn proper<T: Limbs>(n: &[u64]) -> Option<Vec<u64>> {
    let modulus = Modulus::<T>::new(n);
    if prime(&modulus) {
        return None;
    }
    let mut divisor = rho(&modulus).limbs().to_vec();
    while divisor.last() == Some(&0) {
        divisor.pop();
    }
    Some(divisor)
}

const BASES: [u32; 13] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41];
/// The first composite that passes the strong test to all of these bases:
/// J. Sorenson and J. Webster, "Strong Pseudoprimes to Twelve Prime Bases"
/// (Math. Comp. 86, 2017).
const PROVEN: u128 = 3_317_044_064_679_887_385_961_981;

/// The bases must be below the modulus.
fn prime<T: Limbs>(n: &Modulus<T>) -> bool {
    if !BASES.iter().all(|&base| strong(n, base)) {
        return false;
    }
    let limbs = n.modulus().limbs();
    let small = limbs
        .iter()
        .rev()
        .try_fold(0u128, |x, &limb| {
            (x >> 64 == 0).then_some((x << 64) | u128::from(limb))
        })
        .is_some_and(|x| x < PROVEN);
    // R. Baillie and S. Wagstaff, "Lucas Pseudoprimes" (Math. Comp. 35,
    // 1980): no composite is known to pass both kinds of test.
    small || lucas(n)
}
/// The Miller-Rabin test to one base.
fn strong<T: Limbs>(n: &Modulus<T>, base: u32) -> bool {
    let mut odd = n.modulus().clone();
    odd.limbs_mut()[0] -= 1;
    let twos = strip_twos(odd.limbs_mut());
    let (one, last) = (n.one(), n.sub(&n.zero(), &n.one()));
    let mut x = n.pow(&n.small(base), odd.limbs());
    if x == one || x == last {
        return true;
    }
    for _ in 1..twos {
        x = n.mul(&x, &x);
        if x == last {
            return true;
        }
    }
    false
}

/// The Jacobi symbol (a/n) for odd n.
fn jacobi(mut a: u32, mut n: u32) -> i32 {
    let mut sign = 1;
    a %= n;
    while a != 0 {
        while a % 2 == 0 {
            a /= 2;
            if matches!(n % 8, 3 | 5) {
                sign = -sign;
            }
        }
        std::mem::swap(&mut a, &mut n);
        if a % 4 == 3 && n % 4 == 3 {
            sign = -sign;
        }
        a %= n;
    }
    if n == 1 {
        sign
    } else {
        0
    }
}
/// The strong Lucas test with Selfridge's parameters: D is the first of 5,
/// -7, 9, -11, ... with (D/n) = -1, P = 1, and Q = (1 - D) / 4.
fn lucas<T: Limbs>(n: &Modulus<T>) -> bool {
    let limbs = n.modulus().limbs();
    // No such D exists for a square.
    let value = to_nat(limbs.to_vec());
    let root = value.sqrt();
    if root.mul(&root) == value {
        return false;
    }
    let mut size = 5;
    // Every D here is 1 modulo 4, so reciprocity gives (D/n) = (n/|D|).
    while jacobi(remainder(limbs, size), size) != -1 {
        size += 2;
    }
    let signed = |negative: bool, value| {
        let value = n.small(value);
        if negative {
            n.sub(&n.zero(), &value)
        } else {
            value
        }
    };
    let negative = size % 4 == 3;
    let d = signed(negative, size);
    let q = if negative {
        n.small((size + 1) / 4)
    } else {
        signed(true, (size - 1) / 4)
    };

    // n + 1 = odd * 2^twos. Halving n first keeps the sum in its limbs.
    let mut odd = n.modulus().clone();
    let mut high = 0;
    for limb in odd.limbs_mut().iter_mut().rev() {
        let low = *limb & 1;
        *limb = (*limb >> 1) | (high << 63);
        high = low;
    }
    for limb in odd.limbs_mut() {
        *limb = limb.wrapping_add(1);
        if *limb != 0 {
            break;
        }
    }
    let twos = 1 + strip_twos(odd.limbs_mut());

    // U(0) = 0, V(0) = 2, and Q^0 = 1. Double the index for each bit of
    // the exponent, and step it by one for each bit that is set.
    let mut u = n.zero();
    let mut v = n.add(&n.one(), &n.one());
    let mut power = n.one();
    let double = |v: &T, power: &T| n.sub(&n.mul(v, v), &n.add(power, power));
    for &limb in odd.limbs().iter().rev() {
        for bit in (0..64).rev() {
            u = n.mul(&u, &v);
            v = double(&v, &power);
            power = n.mul(&power, &power);
            if (limb >> bit) & 1 != 0 {
                let next = n.half(&n.add(&u, &v));
                v = n.half(&n.add(&n.mul(&d, &u), &v));
                u = next;
                power = n.mul(&power, &q);
            }
        }
    }
    if is_zero(u.limbs()) {
        return true;
    }
    for _ in 0..twos {
        if is_zero(v.limbs()) {
            return true;
        }
        v = double(&v, &power);
        power = n.mul(&power, &power);
    }
    false
}

/// A proper divisor of a composite. Iterate x^2 + c and compare each value
/// with the one saved at the last power of two.
fn rho<T: Limbs>(n: &Modulus<T>) -> T {
    /// Differences multiplied together before each gcd.
    const BATCH: usize = 128;
    let one = n.one();
    let mut c = one.clone();
    'constant: loop {
        let step = |x: &T| n.add(&n.mul(x, x), &c);
        let mut y = n.add(&one, &one);
        let mut length = 1;
        loop {
            let saved = y.clone();
            // A cycle of this length was already ruled out up to here.
            for _ in 0..length {
                y = step(&y);
            }
            let mut done = 0;
            while done < length {
                let start = y.clone();
                let count = BATCH.min(length - done);
                let mut product = one.clone();
                for _ in 0..count {
                    y = step(&y);
                    product = n.mul(&product, &n.sub(&saved, &y));
                }
                let mut d = n.gcd(&product);
                if d == *n.modulus() {
                    // Several factors met in one batch. Take them singly.
                    y = start;
                    loop {
                        y = step(&y);
                        d = n.gcd(&n.sub(&saved, &y));
                        if !unit(&d) {
                            break;
                        }
                    }
                }
                if d == *n.modulus() {
                    c = n.add(&c, &one);
                    continue 'constant;
                }
                if !unit(&d) {
                    return d;
                }
                done += count;
            }
            length *= 2;
        }
    }
}
fn unit<T: Limbs>(n: &T) -> bool {
    n.limbs()[0] == 1 && is_zero(&n.limbs()[1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lucas_matches_the_published_pseudoprimes() {
        // The strong Lucas pseudoprimes of Baillie and Wagstaff, table 3.
        let mut passed = Vec::new();
        for n in (101..20_000u64).step_by(2) {
            let prime = (3..)
                .step_by(2)
                .take_while(|d| d * d <= n)
                .all(|d| n % d != 0);
            let lucas = lucas(&Modulus::<[u64; 1]>::new(&[n]));
            assert!(lucas || !prime, "{n}");
            if lucas && !prime {
                passed.push(n);
            }
        }
        assert_eq!(passed, [5459, 5777, 10877, 16109, 18971]);
    }

    #[test]
    fn large_factors_need_no_proof_by_factoring() {
        let check = |n: &str, expected: &[&str]| {
            let n: Number = n.parse().unwrap();
            let found = n.factors().unwrap();
            let expected: Vec<Number> = expected.iter().map(|x| x.parse().unwrap()).collect();
            assert_eq!(found, expected, "{n}");
        };
        // A prime whose predecessor is hard to factor.
        let p = "100000000000000000000000000000000000000000000000151";
        check(p, &[p]);
        // 2^521 - 1 uses vectors; 2^127 - 1 fills two limbs.
        let power: Number = "2".parse().unwrap();
        let mersenne = power.pow(521, 0).unwrap().sub(&"1".parse().unwrap());
        assert_eq!(mersenne.factors().unwrap(), std::slice::from_ref(&mersenne));
        let m127 = "170141183460469231731687303715884105727";
        check(m127, &[m127]);
        // The least composites that pass 12 and 13 bases.
        check(
            "318665857834031151167461",
            &["399165290221", "798330580441"],
        );
        check(
            "3317044064679887385961981",
            &["1287836182261", "2575672364521"],
        );
        // Two close primes, and a square, above the trial limit.
        check("18446743979220271189", &["4294967279", "4294967291"]);
        check("18446743927680663841", &["4294967279", "4294967279"]);
    }
}
