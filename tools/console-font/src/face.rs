//! The measures of each size and weight. All eight share the shapes of `ascii` and `latin`,
//! which place every stem and bar with these, so that at each size they meet whole pixels.

use crate::pen::Nib;

#[derive(Clone, Copy)]
pub struct Face {
    pub height: usize,
    pub width: usize,
    /// The cell's rows above the baseline.
    pub baseline: usize,
    /// Heights above the baseline: of `x`, of `H`, and of `l`.
    pub x: f64,
    pub cap: f64,
    pub asc: f64,
    /// How far `p` goes below the baseline.
    pub desc: f64,
    /// Where the ink of `H` begins and ends.
    pub l: f64,
    pub r: f64,
    pub nib: Nib,
    /// How far a round letter goes past a flat one, above and below.
    pub over: f64,
    pub bold: bool,
}

const fn face(
    [height, width, baseline]: [usize; 3],
    [x, cap, asc, desc]: [f64; 4],
    [l, r, v, h, over]: [f64; 5],
    bold: bool,
) -> Face {
    Face { height, width, baseline, x, cap, asc, desc, l, r, nib: Nib { v, h }, over, bold }
}

/// Each size, regular and then bold.
pub const FACES: [Face; 8] = [
    face([16, 7, 11], [7.0, 9.0, 10.0, 3.0], [1.0, 6.0, 1.2, 1.0, 0.1], false),
    face([16, 7, 11], [7.0, 9.0, 10.0, 3.0], [0.7, 6.3, 1.9, 1.3, 0.1], true),
    face([20, 9, 14], [8.0, 11.0, 12.0, 4.0], [1.0, 8.0, 1.5, 1.25, 0.15], false),
    face([20, 9, 14], [8.0, 11.0, 12.0, 4.0], [0.8, 8.2, 2.4, 1.6, 0.15], true),
    face([24, 11, 17], [10.0, 13.0, 15.0, 4.0], [1.0, 10.0, 1.85, 1.5, 0.2], false),
    face([24, 11, 17], [10.0, 13.0, 15.0, 4.0], [0.9, 10.1, 2.9, 2.0, 0.2], true),
    face([32, 14, 22], [14.0, 18.0, 20.0, 6.0], [2.0, 12.0, 2.4, 2.0, 0.3], false),
    face([32, 14, 22], [14.0, 18.0, 20.0, 6.0], [1.5, 12.5, 3.7, 2.7, 0.3], true),
];
