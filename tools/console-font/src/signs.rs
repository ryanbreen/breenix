//! The shapes of the characters beside the letters: dashes, quotation marks, arrows, signs, and
//! shapes. The kernel's console draws lines, blocks, shades, and Braille itself (its `boxdraw`), from the size of a cell.

use crate::ascii::Hand;
use crate::face::Face;
use crate::pen::{at, Nib, Path};

/// The control points of a quarter curve that is part of a circle.
const CIRCLE: f64 = 0.5523;

/// A closed curve around a point.
fn ring((x, y): (f64, f64), (across, up): (f64, f64)) -> Path {
    let (a, b) = (across * CIRCLE, up * CIRCLE);
    at(x, y + up)
        .c((x + a, y + up), (x + across, y + b), (x + across, y))
        .c((x + across, y - b), (x + a, y - up), (x, y - up))
        .c((x - a, y - up), (x - across, y - b), (x - across, y))
        .c((x - across, y + b), (x - a, y + up), (x, y + up))
}

#[allow(non_snake_case)]
impl Hand {
    pub fn sign(&mut self, c: char) {
        let Face { height, width, baseline, x, cap, asc, desc, l, r, nib, .. } = self.f;
        let Nib { v, h } = nib;
        let (C, S, w, wide) = (self.C(), self.S(), width as f64, self.wide());
        let thin = nib.scaled(0.85).at_least(1.0);
        // A square of this half size stands in the middle of the capitals.
        let (m, half) = (cap / 2.0, wide / 2.0);
        // Where an arrow or a minus sign lies.
        let axis = self.bar_at(cap * 0.46);
        let round = |scale: f64| ring((C, m), (half * scale, half * scale));
        match c {
            'π' => {
                let y = x - h / 2.0;
                self.bar(l - 0.2, r + 0.2, y);
                let (left, right) = (self.stem_at(C - wide * 0.24), self.stem_at(C + wide * 0.24));
                self.stem(left, 0.0, y);
                self.stem(right, 0.0, y);
            }
            '‐' => self.bar(l + wide * 0.22, r - wide * 0.22, self.bar_at(cap * 0.36)),
            '–' => self.bar(l, r, self.bar_at(cap * 0.40)),
            '—' => self.bar(0.0, w, self.bar_at(cap * 0.40)),
            '’' => self.comma(S, asc - self.dot_size()),
            '‚' => self.comma(S - wide * 0.04, 0.0),
            '‘' => self.turned_commas(&[S], asc),
            '“' => self.turned_commas(&self.pair(), asc),
            '”' | '„' => {
                let y = if c == '„' { 0.0 } else { asc - self.dot_size() };
                for x in self.pair() {
                    self.comma(x, y);
                }
            }
            '†' | '‡' => {
                self.stem(S, -desc * 0.5, asc);
                self.bar(l + wide * 0.08, r - wide * 0.08, self.bar_at(asc * 0.70));
                if c == '‡' {
                    self.bar(l + wide * 0.08, r - wide * 0.08, self.bar_at(asc * 0.22));
                }
            }
            '•' => self.d.fill(ring((C, axis), (wide * 0.31, wide * 0.31))),
            '∙' => self.d.fill(ring((C, axis), (wide * 0.20, wide * 0.20))),
            '…' => {
                let size = self.dot_size().min((w - 3.0) / 3.0 * 0.95).max(1.0);
                for n in [0.0, 1.0, 2.0] {
                    let x = w / 6.0 + n * w / 3.0;
                    self.d.rect(x - size / 2.0, 0.0, x + size / 2.0, self.dot_size());
                }
            }
            '′' => self.slant(nib, (C - wide * 0.08, cap * 0.60), (C + wide * 0.12, asc)),
            '″' => {
                for x in [C - wide * 0.24, C + wide * 0.22] {
                    self.slant(thin, (x - wide * 0.06, cap * 0.60), (x + wide * 0.10, asc));
                }
            }
            '‹' | '›' => self.chevron(nib, c == '‹', (x / 2.0, x * 0.34), wide * 0.36),
            '❮' | '❯' => self.chevron(nib.scaled(1.45), c == '❮', (m, cap * 0.46), wide * 0.52),
            '€' => {
                let (top, low) = (cap - h / 2.0, h / 2.0);
                let L = self.L() + wide * 0.12;
                self.s(at(self.R(), cap * 0.80).vh(C + wide * 0.12, top).hv(L, m).vh(C + wide * 0.12, low).hv(self.R(), cap * 0.20));
                let apart = (h * 0.95).max(1.0).round();
                for y in [self.bar_at(m) + apart, self.bar_at(m) - apart] {
                    self.d.stroke(at(l - 0.4, y).l(C + wide * 0.18, y), Nib { v, h: h.min(apart) * 0.85 });
                }
            }
            '←' | '→' | '↔' => {
                self.bar(l + 0.2, r - 0.2, axis);
                let head = (wide * 0.36, wide * 0.42);
                for (side, tip, drawn) in [(1.0, l, c != '→'), (-1.0, r, c != '←')] {
                    if drawn {
                        let tip = tip + side * v * 0.35;
                        self.s(at(tip + side * head.0, axis + head.1).l(tip, axis).l(tip + side * head.0, axis - head.1));
                    }
                }
            }
            '↑' | '↓' | '↕' => {
                self.stem(S, 0.3, cap - 0.3);
                for (side, tip, drawn) in [(1.0, 0.0, c != '↑'), (-1.0, cap, c != '↓')] {
                    if drawn {
                        let tip = tip + side * h * 0.6;
                        self.s(at(S - wide * 0.42, tip + side * wide * 0.40).l(S, tip).l(S + wide * 0.42, tip + side * wide * 0.40));
                    }
                }
            }
            '↖' | '↗' | '↘' | '↙' => {
                let across = if matches!(c, '↗' | '↘') { 1.0 } else { -1.0 };
                let up = if matches!(c, '↖' | '↗') { 1.0 } else { -1.0 };
                let reach = half - v * 0.4;
                let tip = (C + across * reach, m + up * reach);
                self.s(at(C - across * reach, m - up * reach).l(tip.0, tip.1));
                self.s(at(tip.0 - across * wide * 0.62, tip.1).l(tip.0, tip.1).l(tip.0, tip.1 - up * wide * 0.62));
            }
            '↵' => {
                let (y, right) = (self.bar_at(cap * 0.28), self.R());
                self.s(at(right, cap * 0.86).l(right, y).l(l + 0.4, y));
                let tip = l + v * 0.35;
                self.s(at(tip + wide * 0.32, y + wide * 0.36).l(tip, y).l(tip + wide * 0.32, y - wide * 0.36));
            }
            '↻' => {
                // Three quarters of a circle, and a head at its end.
                let reach = half - v / 2.0;
                let k = reach * CIRCLE;
                self.d.stroke(
                    at(C + reach, m)
                        .c((C + reach, m - k), (C + k, m - reach), (C, m - reach))
                        .c((C - k, m - reach), (C - reach, m - k), (C - reach, m))
                        .c((C - reach, m + k), (C - k, m + reach), (C, m + reach)),
                    thin,
                );
                let size = wide * 0.34;
                self.d.polygon(vec![(C - 0.1, m + reach + size), (C + size * 1.35, m + reach), (C - 0.1, m + reach - size)]);
            }
            '⇐' | '⇒' => {
                let side = if c == '⇐' { 1.0 } else { -1.0 };
                let tip = C - side * (half - v * 0.35);
                let apart = (wide * 0.20).max(1.0);
                for y in [axis + apart, axis - apart] {
                    self.d.stroke(at(tip + side * apart, y).l(C + side * half, y), thin);
                }
                self.d.stroke(at(tip + side * wide * 0.46, axis + wide * 0.50).l(tip, axis).l(tip + side * wide * 0.46, axis - wide * 0.50), thin);
            }
            '⇑' | '⇓' => {
                let (side, tip) = if c == '⇓' { (1.0, h * 0.6) } else { (-1.0, cap - h * 0.6) };
                let apart = (wide * 0.20).max(1.0);
                for x in [C + apart, C - apart] {
                    self.d.stroke(at(x, tip + side * apart).l(x, tip + side * (cap - h * 0.6)), thin);
                }
                self.d.stroke(at(C - wide * 0.50, tip + side * wide * 0.46).l(C, tip).l(C + wide * 0.50, tip + side * wide * 0.46), thin);
            }
            '−' => self.bar(C - half, C + half, axis),
            '√' => {
                let foot = (C - wide * 0.10, h * 0.4);
                self.d.stroke(at(l - 0.2, cap * 0.40).l(l + wide * 0.16, cap * 0.46).l(foot.0, foot.1).l(r + 0.2, asc), thin);
            }
            '∞' => {
                let across = w / 4.0 - thin.v / 2.0 + 0.4;
                for x in [w / 4.0 + 0.2, w * 0.75 - 0.2] {
                    self.d.stroke(ring((x, axis), (across, wide * 0.24)), thin);
                }
            }
            '≈' => {
                for dy in [cap * 0.17, -cap * 0.17] {
                    let mut wave = Hand::new(self.f);
                    wave.draw('~');
                    self.d.place(wave.d, (1.0, 1.0), (0.0, dy));
                }
            }
            '≠' => {
                self.draw('=');
                self.slant(thin, (C - wide * 0.24, cap * 0.10), (C + wide * 0.24, cap * 0.82));
            }
            '≡' => {
                let apart = (cap * 0.24).max(h + 1.0).round();
                for y in [axis - apart, axis, axis + apart] {
                    self.d.stroke(at(l, y).l(r, y), Nib { v, h: h.min(apart - 1.0) });
                }
            }
            '≤' | '≥' => {
                let side = if c == '≤' { 1.0 } else { -1.0 };
                let (near, far, y) = (C - side * half * 0.94, C + side * half * 0.94, cap * 0.56);
                self.s(at(far, y + cap * 0.30).l(near, y).l(far, y - cap * 0.30));
                self.bar(l, r, h / 2.0);
            }
            '⎺' | '⎻' | '⎼' | '⎽' => {
                // The VT100's lines at the first, third, seventh, and ninth of a cell's nine rows.
                let row = match c { '⎺' => 0.0, '⎻' => 2.0, '⎼' => 6.0, _ => 8.0 };
                let high = h.round().max(1.0);
                let top = baseline as f64 - (row / 8.0 * (height as f64 - high)).round();
                self.d.rect(0.0, top - high, w, top);
            }
            '■' => self.d.rect(C - half, m - half, C + half, m + half),
            '□' => self.outline(&[(C - half, m - half), (C + half, m - half), (C + half, m + half), (C - half, m + half)]),
            '▪' => self.d.rect(C - half * 0.6, m - half * 0.6, C + half * 0.6, m + half * 0.6),
            '▫' => {
                let half = half * 0.7;
                self.outline(&[(C - half, m - half), (C + half, m - half), (C + half, m + half), (C - half, m + half)]);
            }
            '▬' => self.d.rect(C - half, m - half * 0.42, C + half, m + half * 0.42),
            '▲' | '△' | '▴' | '▼' | '▽' | '▾' => {
                let size = if matches!(c, '▴' | '▾') { half * 0.66 } else { half + 0.4 };
                let up = if matches!(c, '▲' | '△' | '▴') { 1.0 } else { -1.0 };
                let points = [(C - size, m - up * size * 0.86), (C + size, m - up * size * 0.86), (C, m + up * size * 0.94)];
                if matches!(c, '△' | '▽') { self.outline(&points) } else { self.d.polygon(points.to_vec()) }
            }
            '▶' | '▷' | '▸' | '◀' | '◁' | '◂' => {
                let size = if matches!(c, '▸' | '◂') { half * 0.66 } else { half + 0.4 };
                let right = if matches!(c, '▶' | '▷' | '▸') { 1.0 } else { -1.0 };
                let points = [(C - right * size * 0.86, m - size), (C - right * size * 0.86, m + size), (C + right * size * 0.94, m)];
                if matches!(c, '▷' | '◁') { self.outline(&points) } else { self.d.polygon(points.to_vec()) }
            }
            '◆' | '◇' => {
                let up = half * 1.25;
                let points = [(C, m + up), (w - 0.2, m), (C, m - up), (0.2, m)];
                if c == '◇' { self.outline(&points) } else { self.d.polygon(points.to_vec()) }
            }
            '●' => self.d.fill(round(1.0)),
            '○' => self.d.stroke(ring((C, m), (half - thin.v / 2.0, half - thin.h / 2.0)), thin),
            '◦' => self.d.stroke(ring((C, m), (half * 0.62 - thin.v / 2.0, half * 0.62 - thin.h / 2.0)), thin.scaled(0.8)),
            '★' => {
                // The points of a star of five, and between them those of its inner corners.
                const STAR: [(f64, f64); 10] = [
                    (0.0, 1.0), (0.2351, 0.3236), (0.9511, 0.3090), (0.3804, -0.1236), (0.5878, -0.8090),
                    (0.0, -0.4), (-0.5878, -0.8090), (-0.3804, -0.1236), (-0.9511, 0.3090), (-0.2351, 0.3236),
                ];
                let size = half + 0.6;
                self.d.polygon(STAR.iter().map(|&(x, y)| (C + x * size, m + y * size)).collect());
            }
            '✓' | '✔' => {
                let nib = if c == '✔' { nib.scaled(1.6) } else { nib };
                self.d.stroke(at(l, cap * 0.42).l(l + wide * 0.34, cap * 0.12).l(r, cap * 0.86), nib);
            }
            '✕' | '✖' => {
                let nib = if c == '✖' { nib.scaled(1.6) } else { nib };
                let reach = half - v * 0.3;
                self.d.stroke(at(C - reach, m - reach).l(C + reach, m + reach), nib);
                self.d.stroke(at(C - reach, m + reach).l(C + reach, m - reach), nib);
            }
            '✗' | '✘' => {
                // Written by hand: one stroke is longer than the other.
                let nib = if c == '✘' { nib.scaled(1.6) } else { nib };
                self.d.stroke(at(l + wide * 0.02, cap * 0.02).l(r, cap * 0.96), nib);
                self.d.stroke(at(l, cap * 0.80).l(r - wide * 0.04, cap * 0.14), nib);
            }
            _ => panic!("{c:?} has no shape"),
        }
    }

    /// Where the two marks of a double quotation mark stand.
    fn pair(&self) -> [f64; 2] {
        let apart = (self.wide() * 0.46).max(self.dot_size() + 0.8);
        [self.C() - apart / 2.0, self.C() + apart / 2.0]
    }

    /// Commas turned half around, whose tails end at `top`.
    fn turned_commas(&mut self, places: &[f64], top: f64) {
        for &place in places {
            let mut comma = Hand::new(self.f);
            comma.comma(0.0, 0.0);
            self.d.place(comma.d, (-1.0, -1.0), (place, top - self.f.desc * 0.55));
        }
    }

    fn chevron(&mut self, nib: Nib, left: bool, (y, up): (f64, f64), across: f64) {
        let side = if left { 1.0 } else { -1.0 };
        let tip = self.C() - side * across / 2.0;
        self.d.stroke(at(tip + side * across, y + up).l(tip, y).l(tip + side * across, y - up), nib);
    }

    /// The outline of a shape with corners, inside it.
    fn outline(&mut self, points: &[(f64, f64)]) {
        let nib = self.f.nib.scaled(0.85).at_least(1.0);
        let count = points.len() as f64;
        let middle = points.iter().fold((0.0, 0.0), |sum, point| (sum.0 + point.0 / count, sum.1 + point.1 / count));
        // Four corners of a square need to come in by half a stroke, and sharper ones by more.
        let most = points.iter().fold(0.0, |most: f64, point| most.max((point.0 - middle.0).abs()));
        let scale = 1.0 - nib.v * if points.len() == 4 { 0.5 } else { 0.9 } / most;
        let inside = |point: (f64, f64)| (middle.0 + (point.0 - middle.0) * scale, middle.1 + (point.1 - middle.1) * scale);
        let first = inside(points[0]);
        let around = points[1..].iter().fold(at(first.0, first.1), |path, &point| {
            let (x, y) = inside(point);
            path.l(x, y)
        });
        // The ends of a path are cut square, and going on a little closes the first corner.
        let second = inside(points[1]);
        self.d.stroke(around.l(first.0, first.1).l(first.0 + (second.0 - first.0) * 0.1, first.1 + (second.1 - first.1) * 0.1), nib);
    }
}
