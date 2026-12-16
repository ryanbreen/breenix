//! Integer factorization using Pollard's rho and modular primality checks.
use super::{Error, Nat, Number};

impl Number {
    /// Prime factors in ascending order, with multiplicity. 0 and 1
    /// have empty lists, as in factor. Accept integral values at any scale.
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

fn split(mut n: Nat) -> Vec<Nat> {
    let mut factors = Vec::new();
    if n.zero() {
        return factors;
    }
    for p in BASES {
        loop {
            let mut q = n.clone();
            if q.div_small(p) != 0 {
                break;
            }
            factors.push(Nat::small(p));
            n = q;
        }
    }
    let mut pending = vec![n];
    while let Some(n) = pending.pop() {
        if n == Nat::small(1) {
            continue;
        }
        if prime(&n) {
            factors.push(n);
            continue;
        }
        let d = rho(&n);
        pending.push(n.div_rem(&d).0);
        pending.push(d);
    }
    factors
}

fn pow_mod(mut x: Nat, mut exponent: Nat, n: &Nat) -> Nat {
    let mut result = Nat::small(1);
    while !exponent.zero() {
        if exponent.div_small(2) != 0 {
            result = result.mul(&x).div_rem(n).1;
        }
        if !exponent.zero() {
            x = x.mul(&x).div_rem(n).1;
        }
    }
    result
}

const BASES: [u32; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];

// Called only after removing the small primes above.
fn prime(n: &Nat) -> bool {
    let one = Nat::small(1);
    let last = n.sub(&one);
    let mut odd = last.clone();
    let mut twos = 0;
    while odd.0[0] % 2 == 0 {
        odd.div_small(2);
        twos += 1;
    }
    'base: for p in BASES {
        let mut x = pow_mod(Nat::small(p), odd.clone(), n);
        if x == one || x == last {
            continue;
        }
        for _ in 1..twos {
            x = x.mul(&x).div_rem(n).1;
            if x == last {
                continue 'base;
            }
        }
        return false;
    }
    // Sorenson and Webster, Strong pseudoprimes to twelve prime bases.
    // The first simultaneous counterexample has 24 decimal digits.
    if n.0.len() < 24 {
        return true;
    }

    // Larger candidates use the Lucas primality criterion.
    // An element of order n-1 requires at least n-1 units modulo n.
    let mut divisors = split(last.clone());
    divisors.sort_unstable();
    divisors.dedup();
    let exponents: Vec<_> = divisors.iter().map(|p| last.div_rem(p).0).collect();
    let mut a = Nat::small(2);
    while &a < n {
        if pow_mod(a.clone(), last.clone(), n) != one {
            return false;
        }
        if exponents
            .iter()
            .all(|e| pow_mod(a.clone(), e.clone(), n) != one)
        {
            return true;
        }
        a = a.add(&one);
    }
    false
}

fn gcd(mut a: Nat, mut b: Nat) -> Nat {
    while !b.zero() {
        // Rho spends most of its time here. Once both operands fit,
        // finish Euclid without building decimal quotient tables.
        if a.0.len().max(b.0.len()) <= 38 {
            let value = |n: &Nat| n.0.iter().rev().fold(0u128, |x, &d| x * 10 + u128::from(d));
            let (mut x, mut y) = (value(&a), value(&b));
            while y != 0 {
                (x, y) = (y, x % y);
            }
            let mut digits = Vec::new();
            while x != 0 {
                digits.push((x % 10) as u8);
                x /= 10;
            }
            return Nat(digits);
        }
        let r = a.div_rem(&b).1;
        a = b;
        b = r;
    }
    a
}

fn rho(n: &Nat) -> Nat {
    let one = Nat::small(1);
    let mut c = one.clone();
    loop {
        let f = |x: &Nat| x.mul(x).add(&c).div_rem(n).1;
        let mut slow = Nat::small(2);
        let mut fast = slow.clone();
        loop {
            slow = f(&slow);
            fast = f(&f(&fast));
            if slow == fast {
                break;
            }
            let delta = if slow > fast {
                slow.sub(&fast)
            } else {
                fast.sub(&slow)
            };
            let d = gcd(delta, n.clone());
            if d != one {
                return d;
            }
        }
        c = c.add(&one);
    }
}
