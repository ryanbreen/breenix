//! Unsigned coefficients, least significant decimal digit first.
//! An empty vector represents 0. Otherwise the last digit is nonzero.
use std::cmp::Ordering;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Nat(pub Vec<u8>);

impl Ord for Nat {
    fn cmp(&self, b: &Self) -> Ordering {
        self.0
            .len()
            .cmp(&b.0.len())
            .then_with(|| self.0.iter().rev().cmp(b.0.iter().rev()))
    }
}
impl PartialOrd for Nat {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}

impl Nat {
    pub fn new(mut digits: Vec<u8>) -> Self {
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Self(digits)
    }
    pub fn small(value: u32) -> Self {
        let mut n = Self::default();
        n.step(1, value);
        n
    }
    pub fn zero(&self) -> bool {
        self.0.is_empty()
    }

    // Multiply and accumulate one input digit (also used for long division).
    pub fn step(&mut self, base: u32, digit: u32) {
        let mut carry = u64::from(digit);
        for d in &mut self.0 {
            carry += u64::from(*d) * u64::from(base);
            *d = (carry % 10) as u8;
            carry /= 10;
        }
        while carry != 0 {
            self.0.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    pub fn shift(&self, places: usize) -> Self {
        if self.zero() {
            return Self::default();
        }
        let mut digits = vec![0; places];
        digits.extend_from_slice(&self.0);
        Self(digits)
    }
    pub fn drop_digits(&self, places: usize) -> Self {
        Self(self.0.get(places..).unwrap_or_default().to_vec())
    }
    pub fn add(&self, b: &Self) -> Self {
        let mut digits = Vec::new();
        let mut carry = 0;
        for i in 0..self.0.len().max(b.0.len()) {
            carry += self.0.get(i).unwrap_or(&0) + b.0.get(i).unwrap_or(&0);
            digits.push(carry % 10);
            carry /= 10;
        }
        if carry != 0 {
            digits.push(carry);
        }
        Self(digits)
    }
    pub fn sub(&self, b: &Self) -> Self {
        debug_assert!(self >= b);
        let mut digits = self.0.clone();
        let mut borrow = 0;
        for (i, d) in digits.iter_mut().enumerate() {
            let diff = 10 + *d - b.0.get(i).unwrap_or(&0) - borrow;
            *d = diff % 10;
            borrow = u8::from(diff < 10);
        }
        Self::new(digits)
    }
    pub fn mul(&self, b: &Self) -> Self {
        const KARATSUBA: usize = 64;
        let width = self.0.len().max(b.0.len());
        let short = self.0.len().min(b.0.len());
        if short == 0 {
            return Self::default();
        }
        if short < KARATSUBA {
            let mut digits = vec![0; self.0.len() + b.0.len()];
            for (i, &a) in self.0.iter().enumerate() {
                let mut carry = 0;
                for (j, &d) in b.0.iter().enumerate() {
                    let t = digits[i + j] + a * d + carry;
                    digits[i + j] = t % 10;
                    carry = t / 10;
                }
                digits[i + b.0.len()] = carry;
            }
            return Self::new(digits);
        }
        let k = width / 2;
        let split = |n: &Self| (Self::new(n.0[..k].to_vec()), n.drop_digits(k));
        // A zero high half on the shorter side leaves just two products.
        if short <= k {
            let (long, other) = if self.0.len() == width {
                (self, b)
            } else {
                (b, self)
            };
            let (lo, hi) = split(long);
            return hi.mul(other).shift(k).add(&lo.mul(other));
        }
        // Karatsuba: recover both cross products with one multiplication.
        let (a0, a1) = split(self);
        let (b0, b1) = split(b);
        let low = a0.mul(&b0);
        let high = a1.mul(&b1);
        let cross = a0.add(&a1).mul(&b0.add(&b1)).sub(&low).sub(&high);
        high.shift(2 * k).add(&cross.shift(k)).add(&low)
    }
    pub fn pow(&self, mut exponent: usize) -> Self {
        let mut power = self.clone();
        let mut product = Self::small(1);
        while exponent != 0 {
            if exponent % 2 == 1 {
                product = product.mul(&power);
            }
            exponent /= 2;
            if exponent != 0 {
                power = power.mul(&power);
            }
        }
        product
    }
    pub fn div_small(&mut self, d: u32) -> u32 {
        let mut r = 0u64;
        for x in self.0.iter_mut().rev() {
            r = r * 10 + u64::from(*x);
            *x = (r / u64::from(d)) as u8;
            r %= u64::from(d);
        }
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        r as u32
    }
    pub fn div_rem(&self, d: &Self) -> (Self, Self) {
        assert!(!d.zero());
        if self < d {
            return (Self::default(), self.clone());
        }
        let mut multiples = vec![Self::default()];
        for i in 0..9 {
            multiples.push(multiples[i].add(d));
        }
        let mut q = Vec::with_capacity(self.0.len());
        let mut r = Self::default();
        for &digit in self.0.iter().rev() {
            if !r.zero() || digit != 0 {
                r.0.insert(0, digit);
            }
            let i = multiples.partition_point(|m| m <= &r) - 1;
            if i != 0 {
                r = r.sub(&multiples[i]);
            }
            q.push(i as u8);
        }
        q.reverse();
        (Self::new(q), r)
    }
    pub fn sqrt(&self) -> Self {
        if self.zero() {
            return Self::default();
        }
        // Integer Newton iteration from a strict upper bound. At the floor
        // the next iterate can increase by one for a near-square.
        let mut x = Self::small(1).shift(self.0.len().div_ceil(2));
        loop {
            let mut next = x.add(&self.div_rem(&x).0);
            next.div_small(2);
            if next >= x {
                return x;
            }
            x = next;
        }
    }
}
