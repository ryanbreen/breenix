//! The shapes of printable ASCII, of U+FFFD, and of `i` and `j` without their dots.
//!
//! Each is a few strokes placed by the measures of a `Face`. `L`, `C`, and `R` below are the
//! middles of a left, a central, and a right stem, and `t` and `b` those of a bar at the top
//! and at the baseline.

use crate::face::Face;
use crate::pen::{at, Drawing, Nib, Path};

pub struct Hand {
    pub f: Face,
    pub d: Drawing,
}

#[allow(non_snake_case)]
impl Hand {
    pub fn new(f: Face) -> Self {
        Self { f, d: Drawing::default() }
    }

    pub fn L(&self) -> f64 {
        self.f.l + self.f.nib.v / 2.0
    }

    pub fn R(&self) -> f64 {
        self.f.r - self.f.nib.v / 2.0
    }

    /// The middle of the cell.
    pub fn C(&self) -> f64 {
        self.f.width as f64 / 2.0
    }

    /// The middle of a central stem, whose left edge is on a whole pixel.
    pub fn S(&self) -> f64 {
        self.stem_at(self.C())
    }

    /// The nearest place to `x` for a stem's middle that puts its left edge on a whole pixel.
    pub fn stem_at(&self, x: f64) -> f64 {
        let half = self.f.nib.v / 2.0;
        if self.f.bold { x } else { (x - half).round() + half }
    }

    /// The nearest place to `y` for a bar's middle that puts its lower edge on a whole pixel.
    pub fn bar_at(&self, y: f64) -> f64 {
        let half = self.f.nib.h / 2.0;
        (y - half).round() + half
    }

    pub fn b(&self) -> f64 {
        self.f.nib.h / 2.0
    }

    pub fn wide(&self) -> f64 {
        self.f.r - self.f.l
    }

    /// A nib with which `stems` stems have at least `gap` pixels between them.
    pub fn fitted(&self, stems: f64, gap: f64) -> Nib {
        let Nib { v, h } = self.f.nib;
        let room = (self.wide() - gap * (stems - 1.0)) / stems;
        Nib { v: v.min(room), h: h.min(room.max(1.0)) }
    }

    /// How far a letter that comes to points goes past `H` on each side.
    pub fn out(&self) -> f64 {
        if self.f.height == 32 { 1.0 } else { 0.25 }
    }

    /// The nib and the middles of the three stems of `m`, the same whole pixels apart.
    pub fn three_stems(&self) -> (Nib, [f64; 3]) {
        let Face { width, bold, nib, .. } = self.f;
        let apart = ((width as f64 - 4.0) / 2.0).ceil();
        let v = (nib.v * 0.86).min(apart - if bold { 0.7 } else { 1.0 }).max(1.0);
        let left = if bold { (width as f64 - 2.0 * apart - v) / 2.0 } else { 1.0 };
        let first = left + v / 2.0;
        (Nib { v, h: nib.h }, [first, first + apart, first + 2.0 * apart])
    }

    pub fn s(&mut self, path: Path) {
        self.d.stroke(path, self.f.nib);
    }

    pub fn stem(&mut self, x: f64, y0: f64, y1: f64) {
        self.s(at(x, y0).l(x, y1));
    }

    pub fn bar(&mut self, x0: f64, x1: f64, y: f64) {
        self.s(at(x0, y).l(x1, y));
    }

    /// A slanted stroke whose ends are cut level, from the middle of one to the middle of
    /// the other.
    pub fn slant(&mut self, nib: Nib, (x0, y0): (f64, f64), (x1, y1): (f64, f64)) {
        let half = nib.half_width(x1 - x0, y1 - y0);
        self.d.polygon(vec![(x0 - half, y0), (x0 + half, y0), (x1 + half, y1), (x1 - half, y1)]);
    }

    /// Half the width of a slanted stroke that goes `across`, edge to edge, and `up`.
    pub fn slant_half(nib: Nib, across: f64, up: f64) -> f64 {
        // The width takes from what the stroke's middle goes across, so go nearer each time.
        (0..8).fold(nib.v / 2.0, |half, _| nib.half_width(across - 2.0 * half, up))
    }

    /// A slanted stroke that touches `x0` at one end and `x1` at the other with its outer
    /// edges.
    pub fn slant_between(&mut self, nib: Nib, (x0, y0): (f64, f64), (x1, y1): (f64, f64)) {
        let half = Self::slant_half(nib, (x1 - x0).abs(), y1 - y0);
        let inward = if x1 > x0 { half } else { -half };
        self.slant(nib, (x0 + inward, y0), (x1 - inward, y1));
    }

    /// A dot in the middle of `x`, as wide as a heavy stem, that begins at `y`.
    pub fn dot(&mut self, x: f64, y: f64) {
        let size = self.dot_size();
        self.d.rect(x - size / 2.0, y, x + size / 2.0, y + size);
    }

    /// A dot is wider than a stem, or it looks lighter than the letters.
    pub fn dot_size(&self) -> f64 {
        let v = self.f.nib.v;
        (v * 1.2).max(v + 0.5)
    }

    /// The closed curve of `o` from `y0` to `y1`, which are the ink's edges.
    pub fn round(&mut self, nib: Nib, x0: f64, x1: f64, y0: f64, y1: f64) {
        let (x0, x1) = (x0 + nib.v / 2.0, x1 - nib.v / 2.0);
        let (y0, y1) = (y0 + nib.h / 2.0, y1 - nib.h / 2.0);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let path = at(cx, y1).hv(x1, cy).vh(cx, y0).hv(x0, cy).vh(cx, y1);
        // The ends of the path are cut square, and a little more covers the seam.
        self.d.stroke(path.l(cx + 0.01, y1), nib);
    }

    /// The bowl of `b` on a stem in the middle of `x0`, out to a side in the middle of `x1`.
    pub fn bowl(&mut self, x0: f64, x1: f64) {
        let Face { x, over, nib, .. } = self.f;
        let (t, b) = (x - nib.h / 2.0 + over, nib.h / 2.0 - over);
        let c = x0 + (x1 - x0) * 0.52;
        let m = x / 2.0;
        self.s(at(x0, m + x * 0.14).vh(c, t).hv(x1, m).vh(c, b).hv(x0, m - x * 0.14));
    }

    /// The arch of `n` from a stem in the middle of `x0` to one in the middle of `x1`.
    pub fn arch(&mut self, nib: Nib, x0: f64, x1: f64) {
        let Face { x, over, .. } = self.f;
        let t = x - nib.h / 2.0 + over;
        let c = x0 + (x1 - x0) * 0.54;
        self.d.stroke(at(x0, x * 0.62).vh(c, t).hv(x1, x * 0.62).l(x1, 0.0), nib);
    }

    /// `S`, from the baseline to `top`.
    fn snake(&mut self, x0: f64, x1: f64, top: f64) {
        let Face { over, nib, .. } = self.f;
        let (t, b) = (top - nib.h / 2.0 + over, nib.h / 2.0 - over);
        let c = (x0 + x1) / 2.0;
        // The upper half is a little smaller, or it looks larger.
        let mid = self.bar_at(top * 0.52);
        let (up, down) = ((t + mid) / 2.0, (mid + b) / 2.0);
        let lean = (top - 7.0).max(0.0) * 0.035;
        self.s(at(x1 - 0.02, t - (t - up) * 0.62)
            .vh(c, t)
            .hv(x0, up)
            .c((x0, up - (up - mid) * 0.75), (c - (c - x0) * 0.6, mid + lean), (c, mid))
            .c((c + (x1 - c) * 0.6, mid - lean), (x1, down + (mid - down) * 0.75), (x1, down))
            .vh(c, b)
            .hv(x0 + 0.02, b + (down - b) * 0.62));
    }

    pub fn ascii(&mut self, c: char) {
        let f = self.f;
        let Face { x, cap, asc, desc, l, r, nib, over, .. } = f;
        let Nib { v, h } = nib;
        let (L, C, R, S, b) = (self.L(), self.C(), self.R(), self.S(), self.b());
        let (wide, w) = (self.wide(), f.width as f64);
        // The middles of bars at the tops of small and of capital letters, flat and round.
        let (t, kt) = (x - h / 2.0, cap - h / 2.0);
        let (to, ko, bo) = (t + over, kt + over, b - over);
        let mid = self.bar_at(cap / 2.0);
        match c {
            ' ' => {}
            'a' => {
                let m = self.bar_at(x * 0.52);
                self.s(at(L + wide * 0.03, x * 0.77).vh(C - wide * 0.02, to).hv(R, x * 0.66).l(R, 0.0));
                self.s(at(R, m)
                    .l(C + wide * 0.04, m)
                    .hv(L, (m + b) / 2.0)
                    .vh(C - wide * 0.03, bo)
                    .c((C + wide * 0.18, bo), (R, x * 0.17), (R, x * 0.32)));
            }
            'b' => {
                self.stem(L, 0.0, asc);
                self.bowl(L, R);
            }
            'c' => self.s(at(R - 0.02, x * 0.70)
                .vh(C + wide * 0.03, to)
                .hv(L, x / 2.0)
                .vh(C + wide * 0.03, bo)
                .hv(R - 0.02, x * 0.30)),
            'd' => {
                self.stem(R, 0.0, asc);
                self.bowl(R, L);
            }
            'e' => {
                let m = self.bar_at(x * 0.5);
                self.s(at(L, m)
                    .l(R, m)
                    .l(R, x * 0.60)
                    .vh(C, to)
                    .hv(L, x / 2.0)
                    .vh(C + wide * 0.04, bo)
                    .hv(R - wide * 0.02, x * 0.23));
            }
            'f' => {
                let s = self.stem_at(C - wide * 0.08);
                let turn = (asc - x) * 0.95;
                let top = asc - h / 2.0;
                self.s(at(r, top).l(s + turn * 1.05, top).hv(s, top - turn).l(s, 0.0));
                self.bar(l, r - (wide * 0.08).round(), t);
            }
            'g' => {
                self.s(at(R, x).l(R, 0.0).vh(C, h / 2.0 - desc - over * 0.5).hv(L + wide * 0.04, -desc * 0.52));
                self.bowl(R, L);
            }
            'h' => {
                self.stem(L, 0.0, asc);
                self.arch(nib, L, R);
            }
            'i' | 'ı' => {
                self.bar(l + wide * 0.08, S, t);
                self.stem(S, 0.0, x);
                self.bar(l, r, b);
                if c == 'i' {
                    self.dot(S, asc - self.dot_size());
                }
            }
            'j' | 'ȷ' => {
                let s = self.stem_at(C + wide * 0.22);
                self.bar(l + wide * 0.10, s, t);
                self.stem(s, 0.0, x);
                self.s(at(s, 0.1).l(s, 0.0).vh(C - wide * 0.14, h / 2.0 - desc).l(l, h / 2.0 - desc));
                if c == 'j' {
                    self.dot(s, asc - self.dot_size());
                }
            }
            'k' => {
                self.stem(L, 0.0, asc);
                self.arms(x, x * 0.42);
            }
            'l' => {
                let s = self.stem_at(C - wide * 0.08);
                let turn = x * 0.30;
                let top = asc - h / 2.0;
                self.bar(l - wide * 0.02, s, top);
                self.s(at(s, asc).l(s, turn).vh(s + turn, b).l(r, b));
            }
            'm' => {
                let (nib, stems) = self.three_stems();
                self.d.stroke(at(stems[0], 0.0).l(stems[0], x), nib);
                let t = x - nib.h / 2.0 + over;
                for (from, to) in [(stems[0], stems[1]), (stems[1], stems[2])] {
                    let turn = from + (to - from) * 0.55;
                    self.d.stroke(at(from, x * 0.68).vh(turn, t).hv(to, x * 0.70).l(to, 0.0), nib);
                }
            }
            'n' => {
                self.stem(L, 0.0, x);
                self.arch(nib, L, R);
            }
            'o' => self.round(nib, l, r, -over, x + over),
            'p' => {
                self.stem(L, -desc, x);
                self.bowl(L, R);
            }
            'q' => {
                self.stem(R, -desc, x);
                self.bowl(R, L);
            }
            'r' => {
                let s = self.stem_at(L + wide * 0.10);
                self.stem(s, 0.0, x);
                self.s(at(s, x * 0.52).vh(s + (r - s) * 0.62, to).hv(r - v * 0.45, x * 0.71));
            }
            's' => self.snake(L + wide * 0.01, R - wide * 0.01, x),
            't' => {
                let s = self.stem_at(C - wide * 0.12);
                let turn = x * 0.30;
                self.s(at(s, x + ((asc - x) * 0.72).round()).l(s, turn).vh(s + turn, b).l(r, b));
                self.bar(l, r, t);
            }
            'u' => {
                self.stem(R, 0.0, x);
                let turn = x * 0.38;
                let c = L + (R - L) * 0.46;
                self.s(at(L, x).l(L, turn).vh(c, bo).hv(R, turn));
            }
            'v' => self.vee(nib, l - self.out(), r + self.out(), x),
            'w' => self.double_vee(x, x * 0.70),
            'x' => {
                let out = wide * 0.03;
                self.slant_between(nib, (l - out, 0.0), (r + out, x));
                self.slant_between(nib, (r + out, 0.0), (l - out, x));
            }
            'y' => {
                // The right stroke goes on below the baseline and turns to the left.
                let (l, r) = (l - self.out(), r + self.out());
                let half = Self::slant_half(nib, (r - l) / 2.0 + v / 2.0, x);
                let foot = (l + r) / 2.0;
                let per = (r - half - foot) / x;
                let low = -desc * 0.42;
                self.slant(nib, (foot, 0.0), (l + half, x));
                self.slant(nib, (foot + per * low, low), (r - half, x));
                let end = h / 2.0 - desc;
                self.s(at(foot + per * (low + 0.4), low + 0.4)
                    .l(foot + per * low, low)
                    .c((foot + per * low * 1.6, low * 1.6), (foot - wide * 0.14, end), (foot - wide * 0.26, end))
                    .l(l + wide * 0.04, end));
            }
            'z' => self.zed(x, l + wide * 0.03, r - wide * 0.03),
            'A' => {
                let nib = nib.scaled(0.94);
                let out = self.out();
                let half = Self::slant_half(nib, wide / 2.0 + out + nib.v / 2.0, cap);
                let foot = l - out + half;
                // A little apart at the top, so that the counter begins sooner.
                let top = C - nib.v * 0.10;
                self.slant(nib, (foot, 0.0), (top, cap));
                self.slant(nib, (2.0 * C - foot, 0.0), (2.0 * C - top, cap));
                let y = self.bar_at(cap * 0.28);
                let at_y = foot + (top - foot) * y / cap;
                self.bar(at_y, 2.0 * C - at_y, y);
            }
            'B' => {
                self.stem(L, 0.0, cap);
                let (up, turn) = (R - wide * 0.05, C - wide * 0.02);
                self.s(at(L, kt).l(turn, kt).hv(up, (kt + mid) / 2.0).vh(turn, mid).l(L, mid));
                self.s(at(turn - 0.1, mid).l(turn, mid).hv(R, (mid + b) / 2.0).vh(turn, b).l(L, b));
            }
            'C' => self.s(at(R, cap * 0.72)
                .vh(C + wide * 0.04, ko)
                .hv(L, cap / 2.0)
                .vh(C + wide * 0.04, bo)
                .hv(R, cap * 0.28)),
            'D' => {
                self.stem(L, 0.0, cap);
                let turn = C - wide * 0.10;
                self.s(at(L, kt)
                    .l(turn, kt)
                    .hv(R, cap * 0.60)
                    .l(R, cap * 0.40)
                    .vh(turn, b)
                    .l(L, b));
            }
            'E' => {
                self.stem(L, 0.0, cap);
                self.bar(l, r, kt);
                self.bar(l, r - (wide * 0.10).round(), mid);
                self.bar(l, r, b);
            }
            'F' => {
                self.stem(L, 0.0, cap);
                self.bar(l, r, kt);
                self.bar(l, r - (wide * 0.10).round(), mid);
            }
            'G' => {
                let m = self.bar_at(cap * 0.44);
                self.s(at(R, cap * 0.74)
                    .vh(C + wide * 0.04, ko)
                    .hv(L, cap / 2.0)
                    .vh(C + wide * 0.03, bo)
                    .hv(R, cap * 0.28)
                    .l(R, m));
                self.bar(C + wide * 0.04, r, m);
            }
            'H' => {
                self.stem(L, 0.0, cap);
                self.stem(R, 0.0, cap);
                self.bar(L, R, mid);
            }
            'I' => {
                self.stem(S, 0.0, cap);
                self.bar(l, r, kt);
                self.bar(l, r, b);
            }
            'J' => {
                let s = self.stem_at(R - wide * 0.06);
                self.bar(C - wide * 0.22, s, kt);
                self.s(at(s, cap).l(s, cap * 0.30).vh(C - wide * 0.06, bo).hv(L - wide * 0.02, cap * 0.25));
            }
            'K' => {
                self.stem(L, 0.0, cap);
                self.arms(cap, cap * 0.42);
            }
            'L' => {
                let s = self.stem_at(L + wide * 0.04);
                self.stem(s, 0.0, cap);
                self.bar(s, r, b);
            }
            'M' => {
                let nib = self.fitted(3.0, 1.0);
                let (a, z) = (l + nib.v / 2.0, r - nib.v / 2.0);
                self.d.stroke(at(a, 0.0).l(a, cap), nib);
                self.d.stroke(at(z, 0.0).l(z, cap), nib);
                let (thin, deep) = (nib.scaled(0.80), self.bar_at(cap * 0.40));
                self.slant(thin, (C, deep), (a, cap));
                self.slant(thin, (C, deep), (z, cap));
            }
            'N' => {
                let nib = self.fitted(3.0, 0.9);
                let (a, z) = (l + nib.v / 2.0, r - nib.v / 2.0);
                self.d.stroke(at(a, 0.0).l(a, cap), nib);
                self.d.stroke(at(z, 0.0).l(z, cap), nib);
                self.slant(nib, (z, 0.0), (a, cap));
            }
            'O' => self.oh(cap),
            'P' => {
                self.stem(L, 0.0, cap);
                let (m, turn) = (self.bar_at(cap * 0.42), C);
                self.s(at(L, kt).l(turn, kt).hv(R, (kt + m) / 2.0).vh(turn, m).l(L, m));
            }
            'Q' => {
                self.oh(cap);
                let low = -desc * 0.66;
                self.slant(nib, (R - wide * 0.02, low), (C + wide * 0.04, h));
            }
            'R' => {
                self.stem(L, 0.0, cap);
                let (m, turn) = (self.bar_at(cap * 0.46), C - wide * 0.02);
                let side = R - wide * 0.03;
                self.s(at(L, kt).l(turn, kt).hv(side, (kt + m) / 2.0).vh(turn, m).l(L, m));
                self.slant_between(nib, (r + wide * 0.05, 0.0), (C - wide * 0.14, m));
            }
            'S' => self.snake(L, R, cap),
            'T' => {
                self.stem(S, 0.0, cap);
                let out = self.out().floor();
                self.bar(l - out, r + out, kt);
            }
            'U' => {
                let turn = cap * 0.34;
                self.s(at(L, cap).l(L, turn).vh(C, bo).hv(R, turn).l(R, cap));
            }
            'V' => self.vee(nib, l - self.out(), r + self.out(), cap),
            'W' => self.double_vee(cap, cap * 0.62),
            'X' => {
                let out = wide * 0.05;
                self.slant_between(nib, (l - out, 0.0), (r + out, cap));
                self.slant_between(nib, (r + out, 0.0), (l - out, cap));
            }
            'Y' => {
                let (out, m) = (wide * 0.06, cap * 0.44);
                let half = Self::slant_half(nib, wide / 2.0 + out, cap - m);
                self.stem(S, 0.0, m + 0.2);
                self.slant(nib, (S, m), (l - out + half, cap));
                self.slant(nib, (S, m), (r + out - half, cap));
            }
            'Z' => self.zed(cap, l, r),
            '0' => {
                self.zero(nib, l + wide * 0.02, r - wide * 0.02);
                // The counter is narrow, so its mark is as thin as the room asks.
                let room = wide - wide * 0.04 - 2.0 * v;
                let mark = Nib { v: (room * 0.40).max(0.9).min(v), h };
                let low = (cap * 0.385).round();
                self.d.stroke(at(C, low).l(C, cap - low), mark);
            }
            '1' => {
                let s = self.stem_at(C + wide * 0.03);
                self.stem(s, 0.0, cap);
                self.bar(l, r, b);
                let reach = wide * 0.36;
                self.d.stroke_in(
                    at(s + wide * 0.1, cap + wide * 0.02).l(s - reach - wide * 0.2, cap - cap * 0.30),
                    nib,
                    [s - reach, 0.0, s, cap],
                );
            }
            '2' => {
                self.s(at(L, cap * 0.76)
                    .vh(C, ko)
                    .hv(R, cap * 0.72)
                    .c((R, cap * 0.50), (L + wide * 0.10, cap * 0.32), (L + wide * 0.02, h * 0.9)));
                self.bar(l, r, b);
            }
            '3' => {
                let (up, turn) = (R - wide * 0.05, C - wide * 0.02);
                self.s(at(L, cap * 0.78).vh(turn, ko).hv(up, (kt + mid) / 2.0).vh(turn, mid).l(C - wide * 0.14, mid));
                self.s(at(C - wide * 0.14, mid).l(turn, mid).hv(R, (mid + b) / 2.0).vh(turn, bo).hv(L - wide * 0.02, cap * 0.22));
            }
            '4' => {
                let s = self.stem_at(R - wide * 0.14);
                let y = self.bar_at(cap * 0.28);
                self.stem(s, 0.0, cap);
                self.bar(l - wide * 0.04, r + wide * 0.04, y);
                let half = Self::slant_half(nib, s - l, cap - y);
                self.slant(nib, (l - wide * 0.04 + half, y), (s - v / 2.0 + half * 0.6, cap));
            }
            '5' => {
                let top = cap * 0.60;
                let left = L + wide * 0.03;
                self.bar(left - v / 2.0, r - wide * 0.05, kt);
                self.stem(left, mid - h * 0.2, cap);
                let low = (top + b) / 2.0;
                self.s(at(left, self.bar_at(top) - h * 0.35)
                    .c((left + wide * 0.10, self.bar_at(top) + over), (C - wide * 0.10, self.bar_at(top) + over), (C, self.bar_at(top) + over))
                    .hv(R, low)
                    .vh(C - wide * 0.04, bo)
                    .hv(L - wide * 0.02, cap * 0.21));
            }
            '6' => {
                let top = self.bar_at(cap * 0.60);
                self.s(at(R - wide * 0.04, cap * 0.80).vh(C + wide * 0.06, ko).hv(L, cap * 0.52).l(L, cap * 0.3));
                self.ring(L, R, top + over, bo);
            }
            '7' => {
                self.bar(l, r, kt);
                let half = Self::slant_half(nib, wide * 0.60, cap);
                self.slant(nib, (l + wide * 0.22 + half * 0.6, 0.0), (r - half, cap));
            }
            '8' => {
                let m = self.bar_at(cap * 0.53);
                self.ring(L + wide * 0.04, R - wide * 0.04, ko, m);
                self.ring(L, R, m, bo);
            }
            '9' => {
                let low = self.bar_at(cap * 0.40);
                self.s(at(L + wide * 0.04, cap * 0.20).vh(C - wide * 0.06, bo).hv(R, cap * 0.48).l(R, cap * 0.7));
                self.ring(L, R, ko, low - over);
            }
            '!' => {
                self.d.polygon(vec![
                    (S - v * 0.60, cap),
                    (S + v * 0.60, cap),
                    (S + v * 0.42, cap * 0.32),
                    (S - v * 0.42, cap * 0.32),
                ]);
                self.dot(S, 0.0);
            }
            '"' => {
                let first = self.stem_at(C - (wide * 0.20).max(v * 0.5 + 0.5));
                let apart = (wide * 0.40).max(v + 1.0).round();
                for x in [first, first + apart] {
                    self.tick(x, asc, cap * 0.62);
                }
            }
            '\'' => self.tick(S, asc, cap * 0.60),
            '#' => {
                let thin = Nib { v: (v * 0.86).min((wide * 0.24).max(1.0)), h: h * 0.9 };
                let (up, down) = (self.bar_at(cap * 0.67), self.bar_at(cap * 0.31));
                let out = wide * 0.10;
                for y in [up, down] {
                    self.d.stroke(at(l - out, y).l(r + out, y), thin);
                }
                let lean = if f.height == 16 { 0.0 } else { wide * 0.055 };
                for x in [C - wide * 0.22, C + wide * 0.22] {
                    self.slant(thin, (x - lean, 0.0), (x + lean, cap));
                }
            }
            '$' => {
                self.snake(L, R, cap);
                let thin = Nib { v: (v * 0.8).max(1.0), h };
                let up = (cap * 0.16).max(1.0);
                self.d.stroke(at(C, cap - h).l(C, cap + up * 0.8), thin);
                self.d.stroke(at(C, h).l(C, -up), thin);
            }
            '%' => {
                let thin = nib.scaled(if f.bold { 0.62 } else { 0.80 }).at_least(0.95);
                let (high, across) = ((cap * 0.44).round(), (wide * 0.54).max(3.0));
                let edge = (l - self.out()).min((w - 1.0) / 2.0 - across).max(0.0);
                self.round(thin, edge, edge + across, cap - high, cap);
                self.round(thin, w - edge - across, w - edge, 0.0, high);
                self.slant(thin, (l + wide * 0.10, 0.0), (r - wide * 0.10, cap));
            }
            '&' => {
                let m = cap * 0.54;
                let left = L - wide * 0.02;
                let top = C - wide * 0.05;
                // Up from the lower right, around the small loop, and around the large one.
                self.s(at(r + wide * 0.07, 0.0)
                    .l(top - wide * 0.14, m + cap * 0.06)
                    .c((top - wide * 0.30, cap * 0.76), (top - wide * 0.22, ko), (top + wide * 0.02, ko))
                    .c((top + wide * 0.30, ko), (top + wide * 0.32, cap * 0.68), (top, m))
                    .c((left + wide * 0.02, cap * 0.42), (left, cap * 0.34), (left, cap * 0.26))
                    .vh(C - wide * 0.08, bo)
                    .c((C + wide * 0.26, bo), (R, cap * 0.20), (R + wide * 0.02, cap * 0.48)));
            }
            '(' | ')' => {
                let side = if c == '(' { 1.0 } else { -1.0 };
                let (top, low) = (asc, -desc * 0.75);
                let m = (top + low) / 2.0;
                let (ends, belly) = (C + side * wide * 0.26, C - side * wide * 0.16);
                self.s(at(ends, top)
                    .c((belly + side * wide * 0.05, top - (top - m) * 0.34), (belly, m + (top - m) * 0.4), (belly, m))
                    .c((belly, m - (m - low) * 0.4), (belly + side * wide * 0.05, low + (m - low) * 0.34), (ends, low)));
            }
            '*' => {
                let thin = nib.scaled(0.88).at_least(1.0);
                let (y, reach) = (cap * 0.62, cap * 0.27);
                self.d.stroke(at(C, y - reach).l(C, y + reach), thin);
                let (dx, dy) = (reach * 1.0, reach * 0.55);
                self.d.stroke(at(C - dx, y - dy).l(C + dx, y + dy), thin);
                self.d.stroke(at(C - dx, y + dy).l(C + dx, y - dy), thin);
            }
            '+' => {
                let y = self.bar_at(cap * 0.46);
                let reach = wide * 0.5;
                self.bar(C - reach, C + reach, y);
                self.stem(S, y - reach, y + reach);
            }
            ',' => self.comma(S, 0.0),
            '-' => {
                let y = self.bar_at(cap * 0.44);
                let inset = wide * 0.10;
                self.bar(l + inset, r - inset, y);
            }
            '.' => self.dot(S, 0.0),
            '/' => self.slant_between(nib, (l - wide * 0.02, -desc * 0.5), (r + wide * 0.02, asc)),
            '\\' => self.slant_between(nib, (r + wide * 0.02, -desc * 0.5), (l - wide * 0.02, asc)),
            ':' => {
                self.dot(S, 0.0);
                self.dot(S, x - self.dot_size());
            }
            ';' => {
                self.comma(S, 0.0);
                self.dot(S, x - self.dot_size());
            }
            '<' | '>' => {
                let side = if c == '<' { 1.0 } else { -1.0 };
                let y = cap * 0.46;
                let (tip, ends) = (C - side * (wide / 2.0 - v * 0.2), C + side * (wide / 2.0 - v * 0.1));
                let rise = cap * 0.36;
                self.s(at(ends, y + rise).l(tip, y).l(ends, y - rise));
            }
            '=' => {
                let y = self.bar_at(cap * 0.46);
                let apart = (cap * 0.145 + h * 0.18).max(1.0).round();
                self.bar(l, r, y + apart);
                self.bar(l, r, y - apart);
            }
            '?' => {
                let s = S;
                self.s(at(L + wide * 0.02, cap * 0.77)
                    .vh(C, ko)
                    .hv(R, cap * 0.74)
                    .c((R, cap * 0.54), (s, cap * 0.56), (s, cap * 0.30)));
                self.dot(s, 0.0);
            }
            '@' => {
                let nib = Nib { v: v * 0.82, h: h * 0.88 }.at_least(0.95);
                let (a, z) = (l - wide * 0.07 + nib.v / 2.0, r + wide * 0.07 - nib.v / 2.0);
                let (top, low) = (cap - nib.h / 2.0, nib.h / 2.0 - desc * 0.45);
                let middle = (top + low) / 2.0;
                let path = at(z, cap * 0.17)
                    .l(z, middle + cap * 0.10)
                    .vh(C + wide * 0.04, top)
                    .hv(a, middle)
                    .vh(C + wide * 0.06, low)
                    .l(z - wide * 0.02, low);
                self.d.stroke(path, nib);
                let (up, down) = (cap * 0.66, cap * 0.17);
                let inner = C - wide * 0.09;
                let path = at(z, up)
                    .l(C + wide * 0.16, up)
                    .hv(inner, (up + down) / 2.0)
                    .vh(C + wide * 0.16, down)
                    .l(z, down);
                self.d.stroke(path, nib);
            }
            '[' | ']' => {
                let side = if c == '[' { 1.0 } else { -1.0 };
                let s = if side > 0.0 { self.stem_at(C - wide * 0.14) } else { w - self.stem_at(C - wide * 0.14) };
                let (top, low) = (asc - h / 2.0, h / 2.0 - desc * 0.75);
                let low = self.bar_at(low);
                let end = C + side * ((C + wide * 0.36).round() - C);
                self.s(at(end, top).l(s, top).l(s, low).l(end, low));
            }
            '^' => {
                let (low, thin) = (cap * 0.60, nib.scaled(0.95));
                let half = Self::slant_half(thin, wide * 0.5, cap - low);
                self.slant(thin, (l + half * 0.8, low), (C, cap));
                self.slant(thin, (r - half * 0.8, low), (C, cap));
            }
            '_' => {
                let y = self.bar_at(h / 2.0 - desc * 0.70);
                self.bar(0.0, w, y);
            }
            '`' => {
                let (top, low) = (asc, asc - (asc - x) * 0.80);
                self.slant(nib, (C + wide * 0.14, low), (C - wide * 0.14, top));
            }
            '{' | '}' => {
                let side = if c == '{' { 1.0 } else { -1.0 };
                let s = if side > 0.0 { S } else { w - S };
                let (top, low) = (asc - h / 2.0, self.bar_at(h / 2.0 - desc * 0.75));
                let m = self.bar_at((top + low) / 2.0);
                let reach = (C + wide * 0.44).round() - C;
                let (end, tip) = (C + side * reach, C - side * reach);
                let turn = (cap * 0.17).max(1.4);
                let bend = side * wide * 0.18;
                self.s(at(end, top).l(s + bend, top).hv(s, top - turn).l(s, m + turn).vh(s - bend, m).l(tip, m));
                self.s(at(end, low).l(s + bend, low).hv(s, low + turn).l(s, m - turn).vh(s - bend, m).l(tip, m));
            }
            '|' => self.stem(S, -desc, asc),
            '~' => {
                let y = cap * 0.46;
                let rise = cap * 0.085;
                let quarter = (R - L) / 4.0;
                self.s(at(L - 0.1, y - rise * 1.2)
                    .c((L, y + rise * 0.9), (L + quarter * 0.5, y + rise), (L + quarter, y + rise))
                    .c((C - quarter * 0.2, y + rise), (C + quarter * 0.2, y - rise), (R - quarter, y - rise))
                    .c((R - quarter * 0.5, y - rise), (R, y - rise * 0.9), (R + 0.1, y + rise * 1.2)));
            }
            '\u{fffd}' => self.unknown(),
            _ => unreachable!("{c:?} has no shape"),
        }
    }

    /// The two arms of `k`, which meet the stem at `y`.
    pub fn arms(&mut self, top: f64, y: f64) {
        let Face { l, r, nib, .. } = self.f;
        let wide = self.wide();
        let inner = l + nib.v * 0.9;
        self.d.stroke_in(
            at(inner - wide * 0.2, y - (top - y) * 0.2 / 0.8).l(r + wide * 0.12, top + (top - y) * 0.13),
            nib,
            [l, 0.0, r + wide * 0.05, top],
        );
        let meet = l + nib.v + wide * 0.10;
        self.slant_between(nib, (r + wide * 0.06, 0.0), (meet - wide * 0.05, y + (top - y) * 0.36));
    }

    fn vee(&mut self, nib: Nib, l: f64, r: f64, top: f64) {
        let nib = nib.scaled(0.94);
        let (c, apart) = ((l + r) / 2.0, nib.v * 0.10);
        let half = Self::slant_half(nib, (r - l) / 2.0 + nib.v / 2.0, top);
        self.slant(nib, (c - apart, 0.0), (l + half, top));
        self.slant(nib, (c + apart, 0.0), (r - half, top));
    }

    fn double_vee(&mut self, top: f64, inner: f64) {
        let nib = self.fitted(3.0, 1.0);
        let nib = Nib { v: nib.v * 0.88, h: nib.h };
        // The outer strokes stand on the feet, and the inner ones are lighter.
        let (l, r, c) = (self.f.l - self.out().max(0.3), self.f.r + self.out().max(0.3), self.C());
        let foot = (r - l) * 0.27;
        let half = nib.v * 0.52;
        for side in [-1.0, 1.0] {
            let edge = if side < 0.0 { l + half } else { r - half };
            self.slant(nib, (c + side * foot, 0.0), (edge, top));
            self.slant(nib.scaled(0.85), (c + side * foot * 0.94, 0.0), (c, inner));
        }
    }

    fn zed(&mut self, top: f64, l: f64, r: f64) {
        let Nib { h, .. } = self.f.nib;
        self.bar(l, r, top - h / 2.0);
        self.bar(l, r, h / 2.0);
        self.slant_between(self.f.nib, (l, h * 0.4), (r, top - h * 0.4));
    }

    pub fn oh(&mut self, top: f64) {
        let Face { l, r, nib, over, .. } = self.f;
        self.round(nib, l, r, -over, top + over);
    }

    /// `0` without its mark: straighter sides than `O`.
    fn zero(&mut self, nib: Nib, l: f64, r: f64) {
        let Face { cap, over, .. } = self.f;
        let (l, r) = (l + nib.v / 2.0, r - nib.v / 2.0);
        let (t, b) = (cap - nib.h / 2.0 + over, nib.h / 2.0 - over);
        let (c, up, down) = ((l + r) / 2.0, cap * 0.62, cap * 0.38);
        let path = at(c, t).hv(r, up).l(r, down).vh(c, b).hv(l, down).l(l, up).vh(c, t);
        self.d.stroke(path.l(c + 0.01, t), nib);
    }

    /// A closed curve through the middles of its strokes.
    pub fn ring(&mut self, l: f64, r: f64, top: f64, low: f64) {
        let Nib { v, h } = self.f.nib;
        self.round(self.f.nib, l - v / 2.0, r + v / 2.0, low - h / 2.0, top + h / 2.0);
    }

    fn tick(&mut self, x: f64, top: f64, low: f64) {
        let v = self.f.nib.v;
        self.d.polygon(vec![(x - v * 0.5, top), (x + v * 0.5, top), (x + v * 0.38, low), (x - v * 0.38, low)]);
    }

    pub fn comma(&mut self, x: f64, y: f64) {
        let v = self.f.nib.v;
        let high = self.dot_size();
        let (a, z) = (x - high / 2.0, x + high / 2.0);
        let low = y - self.f.desc * 0.55;
        self.d.polygon(vec![(a, y + high), (z, y + high), (z, y + high * 0.2), (x - v * 0.05, low), (a - v * 0.35, low), (a + v * 0.2, y)]);
    }

    /// U+FFFD: a question mark cut out of a lozenge.
    fn unknown(&mut self) {
        let Face { asc, desc, width, nib, .. } = self.f;
        let (c, w) = (self.C(), width as f64);
        let (top, low) = (asc + 0.2, -desc * 0.6);
        let m = (top + low) / 2.0;
        self.d.polygon(vec![(c, top), (w, m), (c, low), (0.0, m)]);
        let v = nib.v.min(w * 0.17);
        let k = w * 0.17;
        self.d.cut(vec![
            (c - k, m + k * 1.15), (c - k * 0.5, m + k * 2.0), (c + k * 0.5, m + k * 2.0), (c + k, m + k * 1.15),
            (c + k * 0.8, m + k * 0.3), (c + v * 0.5, m - k * 0.3), (c - v * 0.5, m - k * 0.3), (c - v * 0.5, m + k * 0.35),
            (c + k * 0.3, m + k), (c, m + k * 1.35), (c - k * 0.45, m + k * 1.0),
        ]);
        self.d.cut(vec![(c - v * 0.5, m - k * 0.8), (c + v * 0.5, m - k * 0.8), (c + v * 0.5, m - k * 1.5), (c - v * 0.5, m - k * 1.5)]);
    }
}
