//! Decimal series with guard places. Reduce the argument before summing
//! so convergence does not depend on the magnitude of a trig argument.
use super::{integer, num, Result, N};
struct Precision(usize);
impl Precision {
    fn mul(&self, x: &N, y: &N) -> N {
        x.mul(y, self.0).rescale(self.0)
    }
    fn div(&self, x: &N, y: &N) -> N {
        x.div(y, self.0).unwrap()
    }
    // atan(t) or atanh(t), with |t| <= 1/2.
    fn odd(&self, t: &N, alternating: bool) -> N {
        let mut step = self.mul(t, t);
        if alternating {
            step = N::default().sub(&step)
        }
        let mut p = t.clone();
        let mut sum = t.clone();
        for i in 1usize.. {
            p = self.mul(&p, &step);
            let term = self.div(&p, &num(2 * i + 1));
            if term.is_zero() {
                break;
            }
            sum = sum.add(&term);
        }
        sum
    }
    fn atan(&self, x: &N) -> N {
        // tan(theta/2) = tan(theta)/(1 + sec(theta)).
        let mut t = x.clone();
        let mut factor = 1;
        while t > num(".5") || t < num("-.5") {
            let sec = num(1).add(&self.mul(&t, &t)).sqrt(self.0).unwrap();
            t = self.div(&t, &num(1).add(&sec));
            factor *= 2;
        }
        self.mul(&self.odd(&t, true), &num(factor))
    }
    fn log(&self, x: &N) -> N {
        let mut t = x.clone();
        let mut factor = 2u64;
        while t > num(2) || t < num(".5") {
            t = t.sqrt(self.0).unwrap();
            factor *= 2;
        }
        let z = self.div(&t.sub(&num(1)), &t.add(&num(1)));
        self.mul(&self.odd(&z, false), &num(factor))
    }
    fn exp(&self, x: &N) -> N {
        let mut t = x.clone();
        let mut halves = 0;
        while t > num(1) || t < num(-1) {
            t = self.div(&t, &num(2));
            halves += 1
        }
        let mut term = num(1);
        let mut sum = num(1);
        for i in 1usize.. {
            term = self.div(&self.mul(&term, &t), &num(i));
            if term.is_zero() {
                break;
            }
            sum = sum.add(&term);
        }
        for _ in 0..halves {
            sum = self.mul(&sum, &sum)
        }
        sum
    }
    // The sine, cosine and integer-order Bessel series all advance
    // two powers at a time, with different pairs of denominator factors.
    fn series(&self, kind: &str, x: &N, order: i64, cache: &mut Option<(usize, N)>) -> N {
        let n = order.unsigned_abs();
        let t = if kind == "j" {
            self.div(x, &num(2))
        } else {
            if cache.as_ref().is_none_or(|(digits, _)| *digits < self.0) {
                *cache = Some((self.0, self.mul(&num(8), &self.atan(&num(1)))));
            }
            x.rem(&cache.as_ref().unwrap().1, 0).unwrap()
        };
        let mut term = if kind == "s" { t.clone() } else { num(1) };
        if kind == "j" {
            for k in 1..=n {
                term = self.div(&self.mul(&term, &t), &num(k));
                if term.is_zero() {
                    break;
                }
            }
            if order < 0 && n % 2 == 1 {
                term = N::default().sub(&term)
            }
        }
        let mut sum = term.clone();
        let step = N::default().sub(&self.mul(&t, &t));
        for k in 1u64.. {
            let (a, b) = match kind {
                "s" => (2 * k, 2 * k + 1),
                "c" => (2 * k, 2 * k - 1),
                _ => (k, n + k),
            };
            term = self.div(&self.mul(&term, &step), &num(a as u128 * b as u128));
            if term.is_zero() {
                break;
            }
            sum = sum.add(&term);
        }
        sum
    }
}
pub fn evaluate(name: &str, args: &[N], scale: usize, cache: &mut Option<(usize, N)>) -> Result<N> {
    let (order, x) = match (name, args) {
        ("j", [n, x]) => (integer(n)?, x),
        ("s" | "c" | "a" | "e" | "l", [x]) => (0, x),
        _ => return Err(format!("Function {name} not defined")),
    };
    let mut guard = 12 + x.to_string().len().saturating_sub(x.scale());
    if matches!(name, "e" | "j") {
        let magnitude = integer(x)?.unsigned_abs() as usize;
        // e^-3 < 0.1. Beyond this bound truncation is certainly zero.
        if name == "e" && x.is_negative() && magnitude > scale.saturating_mul(3) {
            return Ok(N::default().rescale(scale));
        }
        // log10(e) < 0.435. Allow for digits of the result or, for
        // alternating Bessel terms, digits lost through cancellation.
        guard += magnitude.saturating_mul(435).div_ceil(1000);
    }
    let p = Precision(scale + guard);
    Ok(match name {
        "a" => p.atan(x),
        "e" => p.exp(x),
        "l" if x <= &N::default() => num(1).sub(&num(10).pow(scale as i64, 0).unwrap()),
        "l" => p.log(x),
        _ => p.series(name, x, order, cache),
    }
    .rescale(scale))
}
