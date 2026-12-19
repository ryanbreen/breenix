//! Arithmetic modulo an odd number on little-endian 64-bit limbs.
//!
//! Multiplication follows P. Montgomery, "Modular Multiplication Without
//! Trial Division" (Math. Comp. 44, 1985): with R = 2^(64 * limbs), the
//! product of a and b is a * b / R modulo n. The greatest common divisor is
//! the binary algorithm of Knuth, TAOCP volume 2, section 4.5.2.
use std::cmp::Ordering;

/// One size of number. Arrays keep the common sizes on the stack.
pub trait Limbs: Clone + PartialEq {
    /// The low limbs of `value`, padded with zeroes to this size.
    fn sized(value: &[u64]) -> Self;
    fn limbs(&self) -> &[u64];
    fn limbs_mut(&mut self) -> &mut [u64];
}
impl<const N: usize> Limbs for [u64; N] {
    #[inline(always)]
    fn sized(value: &[u64]) -> Self {
        let mut limbs = [0; N];
        for (to, from) in limbs.iter_mut().zip(value) {
            *to = *from;
        }
        limbs
    }
    #[inline(always)]
    fn limbs(&self) -> &[u64] {
        self
    }
    #[inline(always)]
    fn limbs_mut(&mut self) -> &mut [u64] {
        self
    }
}
impl Limbs for Vec<u64> {
    fn sized(value: &[u64]) -> Self {
        value.to_vec()
    }
    fn limbs(&self) -> &[u64] {
        self
    }
    fn limbs_mut(&mut self) -> &mut [u64] {
        self
    }
}

#[inline(always)]
fn compare(a: &[u64], b: &[u64]) -> Ordering {
    a.iter().rev().cmp(b.iter().rev())
}
pub fn is_zero(a: &[u64]) -> bool {
    a.iter().all(|&x| x == 0)
}
/// Add b to a and return the carry.
#[inline(always)]
fn add(a: &mut [u64], b: &[u64]) -> bool {
    let mut carry = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (sum, first) = x.overflowing_add(y);
        let (sum, second) = sum.overflowing_add(carry.into());
        *x = sum;
        carry = first | second;
    }
    carry
}
/// Subtract b from a, modulo the size of a.
#[inline(always)]
fn subtract(a: &mut [u64], b: &[u64]) {
    let mut borrow = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (rest, first) = x.overflowing_sub(y);
        let (rest, second) = rest.overflowing_sub(borrow.into());
        *x = rest;
        borrow = first | second;
    }
}
/// Halve a, with `high` as the bit above its top limb.
#[inline(always)]
fn halve(a: &mut [u64], high: bool) {
    let mut above = u64::from(high);
    for x in a.iter_mut().rev() {
        let low = *x & 1;
        *x = (*x >> 1) | (above << 63);
        above = low;
    }
}
/// Shift a nonzero number right until it is odd, and count the shifts.
pub fn strip_twos(a: &mut [u64]) -> usize {
    let mut count = 0;
    while a[0] & 1 == 0 {
        halve(a, false);
        count += 1;
    }
    count
}

/// Arithmetic for one odd modulus. Operands and results are residues below
/// the modulus, scaled by the same power of two.
pub struct Modulus<T> {
    n: T,
    /// The negated inverse of n modulo 2^64.
    inverse: u64,
    one: T,
}
impl<T: Limbs> Modulus<T> {
    pub fn new(n: &[u64]) -> Self {
        let low = n[0];
        // Newton's iteration doubles the correct low bits. An odd number is
        // its own inverse modulo 8, so five rounds reach 96 bits.
        let mut inverse = low;
        for _ in 0..5 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(low.wrapping_mul(inverse)));
        }
        let zero = T::sized(&vec![0; n.len()]);
        let mut modulus = Self {
            n: T::sized(n),
            inverse: inverse.wrapping_neg(),
            one: zero,
        };
        // Double 1 until it is scaled. The first value must be below n.
        let mut one = modulus.one.clone();
        one.limbs_mut()[0] = 1;
        for _ in 0..64 * n.len() {
            one = modulus.add(&one, &one);
        }
        modulus.one = one;
        modulus
    }
    pub fn one(&self) -> T {
        self.one.clone()
    }
    pub fn zero(&self) -> T {
        self.sub(&self.one, &self.one)
    }
    pub fn small(&self, value: u32) -> T {
        let mut sum = self.zero();
        for bit in (0..32 - value.leading_zeros()).rev() {
            sum = self.add(&sum, &sum);
            if (value >> bit) & 1 != 0 {
                sum = self.add(&sum, &self.one);
            }
        }
        sum
    }

    #[inline(always)]
    pub fn add(&self, a: &T, b: &T) -> T {
        let mut sum = a.clone();
        let carry = add(sum.limbs_mut(), b.limbs());
        if carry || compare(sum.limbs(), self.n.limbs()).is_ge() {
            subtract(sum.limbs_mut(), self.n.limbs());
        }
        sum
    }
    #[inline(always)]
    pub fn sub(&self, a: &T, b: &T) -> T {
        let mut rest = a.clone();
        let below = compare(a.limbs(), b.limbs()).is_lt();
        subtract(rest.limbs_mut(), b.limbs());
        if below {
            add(rest.limbs_mut(), self.n.limbs());
        }
        rest
    }
    /// Half of a residue: an odd one becomes even by adding the modulus.
    pub fn half(&self, a: &T) -> T {
        let mut half = a.clone();
        let carry = a.limbs()[0] & 1 != 0 && add(half.limbs_mut(), self.n.limbs());
        halve(half.limbs_mut(), carry);
        half
    }
    /// Add one limb of the product, then the multiple of n that clears the
    /// lowest limb, and shift it out.
    #[inline(always)]
    pub fn mul(&self, a: &T, b: &T) -> T {
        let n = self.n.limbs();
        let mut sum = self.one.clone();
        let t = sum.limbs_mut();
        t.fill(0);
        let mut top = 0u64;
        for &digit in b.limbs() {
            let (mut product, mut reduction) = (0u64, 0u64);
            let mut factor = 0;
            for i in 0..n.len() {
                let x = u128::from(a.limbs()[i]) * u128::from(digit)
                    + u128::from(t[i])
                    + u128::from(product);
                product = (x >> 64) as u64;
                if i == 0 {
                    factor = (x as u64).wrapping_mul(self.inverse);
                }
                let y = u128::from(factor) * u128::from(n[i])
                    + u128::from(x as u64)
                    + u128::from(reduction);
                reduction = (y >> 64) as u64;
                if i > 0 {
                    t[i - 1] = y as u64;
                }
            }
            let high = u128::from(top) + u128::from(product) + u128::from(reduction);
            t[n.len() - 1] = high as u64;
            top = (high >> 64) as u64;
        }
        if top != 0 || compare(t, n).is_ge() {
            subtract(t, n);
        }
        sum
    }
    pub fn pow(&self, base: &T, exponent: &[u64]) -> T {
        let mut power = self.one.clone();
        for &limb in exponent.iter().rev() {
            for bit in (0..64).rev() {
                power = self.mul(&power, &power);
                if (limb >> bit) & 1 != 0 {
                    power = self.mul(&power, base);
                }
            }
        }
        power
    }
    /// The greatest common divisor of a residue and the modulus. Scaling by
    /// a power of two does not change it, because the modulus is odd.
    pub fn gcd(&self, a: &T) -> T {
        let mut u = a.clone();
        let mut v = self.n.clone();
        if is_zero(u.limbs()) {
            return v;
        }
        loop {
            strip_twos(u.limbs_mut());
            match compare(u.limbs(), v.limbs()) {
                Ordering::Equal => return u,
                Ordering::Less => std::mem::swap(&mut u, &mut v),
                Ordering::Greater => (),
            }
            // Both are odd and they differ, so u - v is even and positive.
            subtract(u.limbs_mut(), v.limbs());
        }
    }
    pub fn modulus(&self) -> &T {
        &self.n
    }
}
