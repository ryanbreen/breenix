//! A picture from elsewhere on a drawing, as it shows in a box of any size: a pixel of it as a square where it grows, and
//! the mean of those that a pixel stands for where it shrinks.
use super::{wire::Area, Canvas, Color};
use std::ops::Range;
use std::sync::OnceLock;

pub struct Image {
    pixels: Canvas,
    /// The same at half its size, once it is shown that small.
    half: OnceLock<Box<Image>>,
}
impl From<Canvas> for Image { fn from(pixels: Canvas) -> Self { Self { pixels, half: OnceLock::new() } } }
impl Image {
    pub fn pixels(&self) -> &Canvas { &self.pixels }
    /// What it takes in memory.
    pub fn bytes(&self) -> usize { self.pixels.bytes() + self.half.get().map_or(0, |half| half.bytes()) }
    pub fn size(&self) -> (i32, i32) { let (w, h) = self.pixels.dimensions(); (w as i32, h as i32) }
    fn half(&self) -> &Self {
        self.half.get_or_init(|| {
            let (w, h) = self.pixels.dimensions();
            let mut small = Canvas::new((w / 2).max(1), (h / 2).max(1));
            let all = Area::new(0, 0, (w / 2).max(1) as i32, (h / 2).max(1) as i32);
            for y in 0..all.h { small.color_row((0, 0), y, 0, &self.mean(all, y, 0..all.w)); }
            Box::new(small.into())
        })
    }
    /// The colors of the columns `x` in the row `y` while it fills the box `to`.
    pub fn row(&self, to: Area, y: i32, x: Range<i32>) -> Vec<Color> {
        let (w, h) = self.size();
        if (w, h) == (to.w, to.h) { return x.map(|x| self.pixels.color((x - to.x) as usize, (y - to.y) as usize)).collect(); }
        if w >= 2 * to.w && h >= 2 * to.h && w > 1 && h > 1 { return self.half().row(to, y, x); }
        self.mean(to, y, x)
    }
    fn mean(&self, to: Area, y: i32, x: Range<i32>) -> Vec<Color> {
        let (w, h) = self.size();
        let span = |at: i32, size: i32, of: i32| {
            let place = |n: i32| i64::from(n) * i64::from(of);
            (place(at) / i64::from(size)) as usize..((place(at + 1) - 1) / i64::from(size)) as usize + 1
        };
        let rows = span(y - to.y, to.h, h);
        x.map(|x| {
            let columns = span(x - to.x, to.w, w);
            let mut sum = [0u32; 3];
            for row in rows.clone() { for column in columns.clone() { for (sum, one) in sum.iter_mut().zip(self.pixels.color(column, row)) { *sum += u32::from(one); } } }
            let many = (rows.len() * columns.len()) as u32;
            sum.map(|sum| ((sum + many / 2) / many) as u8)
        }).collect()
    }
}
