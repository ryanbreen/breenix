//! The shapes of Latin-1 and Latin Extended-A, U+00A1 to U+017F: letters of `ascii` with
//! marks, and the letters and signs that have a shape of their own.

use crate::ascii::Hand;
use crate::face::Face;
use crate::pen::{at, Nib};

#[derive(Clone, Copy)]
enum Mark {
    Grave,
    Acute,
    Circumflex,
    Tilde,
    Dots,
    Ring,
    Macron,
    Breve,
    Dot,
    Caron,
    DoubleAcute,
    /// The caron of a tall letter, which stands at its right as an apostrophe.
    SideCaron,
    Cedilla,
    CommaBelow,
    CommaAbove,
    Ogonek,
}

/// The letters with each mark, and those they are made from.
const MARKED: [(Mark, &str, &str); 16] = [
    (Mark::Grave, "ÀÈÌÒÙàèìòù", "AEIOUaeıou"),
    (Mark::Acute, "ÁÉÍÓÚÝáéíóúýĆćĹĺŃńŔŕŚśŹź", "AEIOUYaeıouyCcLlNnRrSsZz"),
    (Mark::Circumflex, "ÂÊÎÔÛâêîôûĈĉĜĝĤĥĴĵŜŝŴŵŶŷ", "AEIOUaeıouCcGgHhJȷSsWwYy"),
    (Mark::Tilde, "ÃÑÕãñõĨĩŨũ", "ANOanoIıUu"),
    (Mark::Dots, "ÄËÏÖÜäëïöüÿŸ", "AEIOUaeıouyY"),
    (Mark::Ring, "ÅåŮů", "AaUu"),
    (Mark::Macron, "ĀāĒēĪīŌōŪū", "AaEeIıOoUu"),
    (Mark::Breve, "ĂăĔĕĞğĬĭŎŏŬŭ", "AaEeGgIıOoUu"),
    (Mark::Dot, "ĊċĖėĠġİŻż", "CcEeGgIZz"),
    (Mark::Caron, "ČčĎĚěŇňŘřŠšŤŽž", "CcDEeNnRrSsTZz"),
    (Mark::DoubleAcute, "ŐőŰű", "OoUu"),
    (Mark::SideCaron, "ďĽľť", "dLlt"),
    (Mark::Cedilla, "ÇçŞşŢţ", "CcSsTt"),
    (Mark::CommaBelow, "ĢĶķĻļŅņŖŗ", "GKkLlNnRr"),
    (Mark::CommaAbove, "ģ", "g"),
    (Mark::Ogonek, "ĄąĘęĮįŲų", "AaEeIiUu"),
];

#[allow(non_snake_case)]
impl Hand {
    pub fn draw(&mut self, c: char) {
        if c.is_ascii() || c == '\u{fffd}' {
            return self.ascii(c);
        }
        for (mark, letters, bases) in MARKED {
            if let Some((_, base)) = letters.chars().zip(bases.chars()).find(|(letter, _)| *letter == c) {
                return self.marked(base, mark);
            }
        }
        self.own_shape(c);
    }

    fn marked(&mut self, base: char, mark: Mark) {
        let full = self.f;
        let below = matches!(mark, Mark::Cedilla | Mark::CommaBelow | Mark::Ogonek);
        let tall = base.is_ascii_uppercase() || matches!(base, 'h' | 'l');
        if tall && !below && !matches!(mark, Mark::SideCaron) {
            // A tall letter with a mark is lower, to leave a gap between the two.
            self.f.cap -= if full.height == 32 { 2.0 } else { 1.0 };
            self.f.asc = self.f.cap;
        }
        self.ascii(base);
        let top = if tall { self.f.cap } else { self.f.x };
        let room = full.baseline as f64 - top;
        let gap = if full.height == 32 { 1.6 } else { 1.0 };
        self.mark(mark, top + gap, top + room.min(gap + full.height as f64 * 0.145));
        self.f = full;
    }

    /// Draw a mark over the letter, from `low` up to `top`, or below it.
    fn mark(&mut self, mark: Mark, low: f64, top: f64) {
        let Face { asc, desc, nib, x, cap, r, .. } = self.f;
        let (C, wide) = (self.C(), self.wide());
        let thin = nib.scaled(0.9).at_least(1.0);
        let Nib { v, h } = thin;
        match mark {
            Mark::Grave => self.slant(thin, (C + wide * 0.13, low), (C - wide * 0.15, top)),
            Mark::Acute => self.slant(thin, (C - wide * 0.13, low), (C + wide * 0.15, top)),
            Mark::DoubleAcute => {
                for x in [C - wide * 0.20, C + wide * 0.22] {
                    self.slant(thin, (x - wide * 0.07, low), (x + wide * 0.10, top));
                }
            }
            Mark::Circumflex | Mark::Caron => {
                let (point, ends) = if matches!(mark, Mark::Caron) { (low, top) } else { (top, low) };
                for side in [-1.0, 1.0] {
                    self.slant(thin, (C + side * wide * 0.27, ends), (C + side * v * 0.1, point));
                }
            }
            Mark::Tilde => {
                let (y, rise) = ((low + top) / 2.0, (top - low) * 0.5 - h * 0.42);
                let (a, z, q) = (C - wide * 0.36, C + wide * 0.36, wide * 0.18);
                self.d.stroke(
                    at(a, y - rise)
                        .c((a + q * 0.4, y + rise * 1.4), (a + q * 1.2, y + rise * 1.4), (C, y))
                        .c((z - q * 1.2, y - rise * 1.4), (z - q * 0.4, y - rise * 1.4), (z, y + rise)),
                    thin,
                );
            }
            Mark::Dots => {
                let apart = (wide * 0.23).max(1.0);
                let size = (v * 1.05).max(1.0);
                for x in [C - apart, C + apart] {
                    self.d.rect(x - size / 2.0, low, x + size / 2.0, low + size);
                }
            }
            Mark::Dot => {
                let x = self.S();
                self.dot(x, low);
            }
            Mark::Ring => {
                let size = (top - low + wide * 0.08).max(3.0);
                let thin = Nib { v, h }.scaled(0.72).at_least(0.85);
                self.round(thin, C - size / 2.0, C + size / 2.0, top - size, top);
            }
            Mark::Macron => {
                let y = self.bar_at((low + top) / 2.0);
                self.d.stroke(at(C - wide * 0.34, y).l(C + wide * 0.34, y), thin);
            }
            Mark::Breve => {
                let side = wide * 0.30;
                self.d.stroke(at(C - side, top).vh(C, low + h / 2.0).hv(C + side, top), thin);
            }
            Mark::SideCaron => {
                let (at_x, end) = (r + wide * 0.10, (cap + x) / 2.0 - 0.6 - h * 0.3);
                self.d.polygon(vec![
                    (at_x - v * 0.5, asc), (at_x + v * 0.5, asc), (at_x, end), (at_x - v * 0.7, end),
                ]);
            }
            Mark::Cedilla => {
                let (deep, y) = (-desc, h * 0.4);
                self.d.stroke(
                    at(C, y)
                        .l(C, deep * 0.32)
                        .c((C + wide * 0.26, deep * 0.34), (C + wide * 0.24, deep + h / 2.0), (C, deep + h / 2.0))
                        .l(C - wide * 0.24, deep + h / 2.0),
                    thin,
                );
            }
            Mark::CommaBelow => {
                let high = -(desc * 0.34).max(1.0);
                self.d.polygon(vec![
                    (C - v * 0.5, high), (C + v * 0.6, high), (C, -desc - h * 0.4), (C - v * 0.8, -desc - h * 0.4),
                ]);
            }
            Mark::CommaAbove => {
                self.d.polygon(vec![
                    (C + v * 0.6, low - h * 0.1), (C - v * 0.5, low - h * 0.1), (C, top + h * 0.2), (C + v * 0.8, top + h * 0.2),
                ]);
            }
            Mark::Ogonek => {
                let foot = r - v * 0.7;
                self.d.stroke(
                    at(foot, h * 0.5)
                        .c((foot - wide * 0.16, -desc * 0.25), (foot - wide * 0.18, h / 2.0 - desc), (foot, h / 2.0 - desc))
                        .l(r + v * 0.2, h / 2.0 - desc),
                    thin,
                );
            }
        }
    }

    /// Put another character here, `by` times as large, with its middle at `x` and its
    /// baseline at `y`, and with strokes `weight` times as heavy as that would make them.
    fn small(&mut self, c: char, by: (f64, f64), weight: f64, x: f64, y: f64) {
        let mut other = Hand::new(self.f);
        other.f.nib = self.f.nib.scaled(weight);
        other.ascii(c);
        self.d.place(other.d, by, (x - self.C() * by.0, y));
    }

    fn own_shape(&mut self, c: char) {
        let f = self.f;
        let Face { x, cap, asc, desc, l, r, nib, over, .. } = f;
        let Nib { v, h } = nib;
        let (L, C, R, S, b) = (self.L(), self.C(), self.R(), self.S(), self.b());
        let wide = self.wide();
        let (t, kt) = (x - h / 2.0, cap - h / 2.0);
        let (ko, bo) = (kt + over, b - over);
        let mid = self.bar_at(cap / 2.0);
        // The nib of what has little room.
        let thin = nib.scaled(0.84).at_least(1.0);
        match c {
            '¡' | '¿' => {
                // The sign turned upside down, from the top of `x` down.
                let mut other = Hand::new(f);
                other.ascii(if c == '¡' { '!' } else { '?' });
                self.d.place(other.d, (-1.0, -1.0), (2.0 * if c == '¡' { S } else { C }, x));
            }
            '¢' => {
                self.ascii('c');
                self.d.stroke(at(S, -h).l(S, x + h), Nib { v: thin.v.min(v), h });
            }
            '£' => {
                let s = self.stem_at(L + wide * 0.16);
                self.s(at(R, cap * 0.76).vh(C + wide * 0.10, ko).hv(s, cap * 0.68).l(s, cap * 0.30)
                    .c((s, cap * 0.16), (L + wide * 0.10, b), (l, b)));
                self.bar(l, r, b);
                self.bar(l, r - wide * 0.16, self.bar_at(cap * 0.44));
            }
            '¤' => {
                let (y, half) = (cap * 0.46, wide * 0.34);
                self.round(thin, C - half, C + half, y - half * 1.05, y + half * 1.05);
                for (dx, dy) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                    let near = half * 0.68;
                    self.d.stroke(at(C + dx * near, y + dy * near).l(C + dx * wide * 0.52, y + dy * wide * 0.52), thin);
                }
            }
            '¥' => {
                self.ascii('Y');
                for y in [cap * 0.40, cap * 0.18] {
                    let y = self.bar_at(y);
                    self.d.stroke(at(l, y).l(r, y), Nib { v, h: (h * 0.8).max(1.0) });
                }
            }
            '¦' => {
                let y = (asc - desc) / 2.0;
                self.stem(S, y + 1.0, asc);
                self.stem(S, -desc, y - 1.0);
            }
            '§' => {
                // Two links of a chain.
                let (top, low) = (asc - thin.h / 2.0, thin.h / 2.0 - desc * 0.5);
                let m = (top + low) / 2.0;
                let reach = (top - low) * 0.17;
                let (a, z) = (l + wide * 0.08 + thin.v / 2.0, r - wide * 0.08 - thin.v / 2.0);
                self.d.stroke(at(z, top - reach * 0.7).vh(C, top).hv(a, top - reach * 0.9).vh(C, m + reach * 0.9).hv(z, m).vh(C, m - reach), thin);
                self.d.stroke(at(a, low + reach * 0.7).vh(C, low).hv(z, low + reach * 0.9).vh(C, m - reach * 0.9).hv(a, m).vh(C, m + reach), thin);
            }
            '¨' => self.mark(Mark::Dots, x + 1.0, asc),
            '¯' => self.mark(Mark::Macron, x + 1.0, asc),
            '´' => self.mark(Mark::Acute, x + 1.0, asc),
            '¸' => self.mark(Mark::Cedilla, x, asc),
            '©' | '®' => {
                let ring = nib.scaled(0.62).at_least(0.8);
                let w = f.width as f64;
                let y = cap * 0.5;
                let high = (w * 0.62).min(cap * 0.56);
                self.round(ring, 0.1, w - 0.1, y - high, y + high);
                self.small(if c == '©' { 'c' } else { 'R' }, if c == '©' { (0.56, 0.60) } else { (0.52, 0.48) }, 1.35, C, y - cap * 0.235);
            }
            'ª' | 'º' => {
                self.small(if c == 'ª' { 'a' } else { 'o' }, (0.76, 0.62), 1.15, C, cap - x * 0.62);
                let y = self.bar_at(cap - x * 0.62 - h * 1.6);
                self.d.stroke(at(C - wide * 0.38, y).l(C + wide * 0.38, y), Nib { v, h: thin.h });
            }
            '«' | '»' => {
                let side = if c == '«' { 1.0 } else { -1.0 };
                let (y, rise) = (x * 0.48, x * 0.30);
                for shift in [-0.25, 0.25] {
                    let c = C + wide * shift;
                    let reach = side * wide * 0.17;
                    self.d.stroke(at(c + reach, y + rise).l(c - reach, y).l(c + reach, y - rise), thin);
                }
            }
            '¬' => {
                let y = self.bar_at(cap * 0.50);
                self.s(at(l, y).l(R, y).l(R, y - cap * 0.26));
            }
            '°' => {
                let size = (wide * 0.62).max(3.0);
                self.round(thin, C - size / 2.0, C + size / 2.0, cap - size * 1.04, cap);
            }
            '±' => {
                let y = self.bar_at(cap * 0.56);
                let reach = wide * 0.44;
                self.bar(C - wide * 0.5, C + wide * 0.5, y);
                self.stem(S, y - reach, y + reach);
                self.bar(l, r, b);
            }
            '²' | '³' | '¹' => {
                let digit = match c { '²' => '2', '³' => '3', _ => '1' };
                self.small(digit, (0.72, 0.60), 1.18, C, cap * 0.42);
            }
            '¼' | '½' | '¾' => {
                let (above, under) = match c { '¼' => ('1', '4'), '½' => ('1', '2'), _ => ('3', '4') };
                let size = (0.56, 0.42);
                self.small(above, size, 1.35, C - wide * 0.30, cap * 0.62);
                self.small(under, size, 1.35, C + wide * 0.30, -cap * 0.04);
                let line = nib.scaled(0.5).at_least(0.7);
                self.slant(line, (l - wide * 0.04, cap * 0.36), (r + wide * 0.04, cap * 0.64));
            }
            'µ' => {
                self.ascii('u');
                self.stem(L, -desc, x);
            }
            '¶' => {
                let (a, z) = (self.stem_at(C + wide * 0.10), R);
                let low = -desc * 0.6;
                self.d.stroke(at(a, low).l(a, cap), thin);
                self.d.stroke(at(z, low).l(z, cap), thin);
                self.bar(a, r, kt);
                // The bowl is filled.
                let edge = l - wide * 0.02;
                let (m, half) = (cap * 0.72, cap * 0.28);
                for step in 0..8 {
                    let inset = half * step as f64 / 8.0;
                    if inset + h / 2.0 < half {
                        self.s(at(a, cap - h / 2.0 - inset)
                            .hv(edge + v / 2.0 + inset * 0.5, m)
                            .vh(a, m - half + h / 2.0 + inset));
                    }
                }
            }
            '·' => self.dot(S, self.bar_at(cap * 0.44) - h / 2.0),
            '×' => {
                let (y, reach) = (cap * 0.46, wide * 0.40);
                self.s(at(C - reach, y - reach).l(C + reach, y + reach));
                self.s(at(C - reach, y + reach).l(C + reach, y - reach));
            }
            '÷' => {
                let y = self.bar_at(cap * 0.46);
                self.bar(l, r, y);
                let size = self.dot_size();
                let gap = (cap * 0.11).max(1.0) + h / 2.0;
                self.dot(S, y + gap);
                self.dot(S, y - gap - size);
            }
            'Æ' => {
                let nib = self.three_stems().0;
                let (s, end) = (self.stem_at(C + wide * 0.04), r + wide * 0.05);
                self.d.stroke(at(s, 0.0).l(s, cap), nib);
                for (from, y) in [(s, kt), (s, mid), (s, b)] {
                    self.d.stroke(at(from, y).l(if y == mid { end - wide * 0.08 } else { end }, y), nib);
                }
                let half = nib.half_width(wide * 0.4, cap);
                let foot = l - wide * 0.08 + half;
                self.slant(nib, (foot, 0.0), (s, cap));
                let y = self.bar_at(cap * 0.28);
                self.d.stroke(at(foot + (s - foot) * y / cap, y).l(s, y), nib);
            }
            'Œ' => {
                let nib = self.three_stems().0;
                let (s, end) = (self.stem_at(C + wide * 0.04), r + wide * 0.05);
                let a = l - wide * 0.05 + nib.v / 2.0;
                self.d.stroke(at(end, kt).l(s, kt).hv(a, cap * 0.64).l(a, cap * 0.36).vh(s, b).l(end, b), nib);
                self.d.stroke(at(s, b).l(s, kt), nib);
                self.d.stroke(at(s, mid).l(end - wide * 0.08, mid), nib);
            }
            'æ' | 'œ' => {
                let (nib, [a, m, z]) = self.three_stems();
                let bar = self.bar_at(x * 0.5);
                let (left, right) = ((a + m) / 2.0, (m + z) / 2.0);
                let (up, low) = (x - nib.h / 2.0, nib.h / 2.0);
                self.d.stroke(at(m, bar).l(z, bar).l(z, x * 0.62).vh(right, up).hv(m, x * 0.62).l(m, x * 0.36)
                    .vh(right, low).hv(z, x * 0.24), nib);
                if c == 'æ' {
                    self.d.stroke(at(a, x * 0.80).vh(left, up).hv(m, x * 0.62), nib);
                    self.d.stroke(at(m, bar).l(left, bar).hv(a, (bar + low) / 2.0).vh(left, low).hv(m, x * 0.36), nib);
                } else {
                    self.d.stroke(at(m, x * 0.62).vh(left, up).hv(a, x * 0.62).l(a, x * 0.38).vh(left, low).hv(m, x * 0.38), nib);
                }
            }
            'Ø' | 'ø' => {
                self.ascii(if c == 'Ø' { 'O' } else { 'o' });
                let top = if c == 'Ø' { cap } else { x };
                let past = (top * 0.05).max(0.5);
                self.slant(nib.scaled(0.72).at_least(0.8), (l - wide * 0.02, -past), (r + wide * 0.02, top + past));
            }
            'Ð' | 'Đ' => {
                self.ascii('D');
                self.bar(l - wide * 0.14, C, mid);
            }
            'đ' => {
                self.ascii('d');
                let y = self.bar_at(asc - (asc - x) * 0.55);
                self.d.stroke(at(C - wide * 0.10, y).l(r + wide * 0.14, y), thin);
            }
            'ð' => {
                // `o` with a stroke that comes down from the upper left into its right side.
                self.round(nib, l, r, -over, x * 0.90 + over);
                self.s(at(C - wide * 0.24, asc - h * 0.3).c((C + wide * 0.10, asc - h * 0.8), (R, x * 0.98), (R, x * 0.44)));
                let y = asc - (asc - x) * 0.45;
                self.d.stroke(at(C - wide * 0.26, y - h * 0.9).l(C + wide * 0.36, y + h * 0.9), thin);
            }
            'Þ' => {
                self.stem(L, 0.0, cap);
                let (top, low) = (self.bar_at(cap * 0.76), self.bar_at(cap * 0.22));
                self.s(at(L, top).l(C, top).hv(R, (top + low) / 2.0).vh(C, low).l(L, low));
            }
            'þ' => {
                self.stem(L, -desc, asc);
                self.bowl(L, R);
            }
            'ß' => {
                let top = asc - h / 2.0;
                let m = self.bar_at(x * 0.60);
                let neck = R - wide * 0.10;
                self.s(at(L, 0.0).l(L, asc * 0.72).vh(C - wide * 0.04, top).hv(neck, asc * 0.80)
                    .c((neck, x * 0.86), (C - wide * 0.02, x * 0.84), (C - wide * 0.02, m + h * 0.2))
                    .c((C - wide * 0.02, x * 0.48), (R, x * 0.52), (R, x * 0.26))
                    .vh(C + wide * 0.10, bo)
                    .l(C - wide * 0.08, bo));
            }
            'Ħ' | 'ħ' => {
                self.ascii(if c == 'Ħ' { 'H' } else { 'h' });
                let y = if c == 'Ħ' { cap * 0.76 } else { asc - (asc - x) * 0.55 };
                let y = self.bar_at(y);
                let (from, to) = if c == 'Ħ' { (l - wide * 0.12, r + wide * 0.12) } else { (l - wide * 0.14, C + wide * 0.12) };
                self.d.stroke(at(from, y).l(to, y), thin);
            }
            'Ŧ' | 'ŧ' => {
                self.ascii(if c == 'Ŧ' { 'T' } else { 't' });
                let y = self.bar_at(if c == 'Ŧ' { cap * 0.46 } else { x * 0.44 });
                self.d.stroke(at(l + wide * 0.10, y).l(r - wide * 0.10, y), thin);
            }
            'Ł' | 'ł' => {
                self.ascii(if c == 'Ł' { 'L' } else { 'l' });
                let (s, y) = if c == 'Ł' { (L + wide * 0.04, cap * 0.50) } else { (C - wide * 0.06, asc * 0.50) };
                let reach = wide * 0.34;
                self.d.stroke(at(s - reach, y - reach * 0.62).l(s + reach * 1.1, y + reach * 0.70), thin);
            }
            'ĸ' => {
                self.stem(L, 0.0, x);
                self.arms(x, x * 0.42);
            }
            'ŉ' => {
                self.ascii('n');
                let (c, top) = (l + v * 0.6, asc + 0.4);
                self.d.polygon(vec![(c - v * 0.5, top), (c + v * 0.5, top), (c, x + 0.8), (c - v * 0.8, x + 0.8)]);
            }
            'ŋ' | 'Ŋ' => {
                if c == 'Ŋ' {
                    self.f.x = cap;
                }
                self.ascii('n');
                self.f = f;
                let end = h / 2.0 - desc;
                self.s(at(R, h).l(R, -0.1).vh(C + wide * 0.02, end).l(C - wide * 0.12, end));
            }
            'ſ' => {
                let s = self.stem_at(C - wide * 0.08);
                let (turn, top) = ((asc - x) * 0.95, asc - h / 2.0);
                self.s(at(r, top).l(s + turn * 1.05, top).hv(s, top - turn).l(s, 0.0));
                self.bar(l + wide * 0.06, s, t);
            }
            'ĳ' => {
                for s in [L, R] {
                    let low = if s == L { 0.0 } else { 0.1 };
                    self.stem(s, low, x);
                    self.dot(s, asc - self.dot_size());
                }
                self.s(at(R, 0.2).l(R, 0.0).vh(C + wide * 0.02, h / 2.0 - desc).l(C - wide * 0.14, h / 2.0 - desc));
            }
            'Ĳ' => {
                self.stem(L, 0.0, cap);
                self.s(at(R, cap).l(R, cap * 0.24).vh(R - wide * 0.24, bo).l(C - wide * 0.10, bo));
            }
            'Ŀ' | 'ŀ' => {
                self.ascii(if c == 'Ŀ' { 'L' } else { 'l' });
                self.dot(R, cap * 0.44);
            }
            'ı' => self.ascii(c),
            _ => unreachable!("{c:?} has no shape"),
        }
    }
}
