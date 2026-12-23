//! The few SVE instructions that are decoded: the floating-point multiplication by an
//! indexed element, and the predicated multiply-accumulate that writes the addend.
use super::*;

/// None for any other SVE encoding.
pub(super) fn decode(w: Word) -> Option<Inst> {
    if !w.bit(21) {
        return None;
    }
    let size = w.bits(22, 2);
    let (d, n) = (w.d(), w.n());
    match w.bits(24, 8) {
        // Arm ARM, "SVE floating-point multiply (indexed)". The index takes the bits that
        // the element size leaves over, and half-words borrow one from the size.
        0x64 => {
            let name = match w.bits(10, 6) {
                0b001000 => "fmul",
                0b001010 if size < 2 => "bfmul",
                _ => return None,
            };
            let (size, m, index) = match size {
                2 => ('s', w.bits(16, 3), w.bits(19, 2)),
                3 => ('d', w.bits(16, 4), w.bits(20, 1)),
                _ => ('h', w.bits(16, 3), w.bits(22, 1) << 2 | w.bits(19, 2)),
            };
            op(
                name,
                format!("z{d}.{size}, z{n}.{size}, z{m}.{size}[{index}]"),
            )
        }
        // Arm ARM, "SVE floating-point multiply-accumulate writing addend". Without a size
        // of its own, the element is a BFloat16.
        0x65 if !w.bit(15) => {
            let name = match (size, w.bits(13, 2)) {
                (0, 0) => "bfmla",
                (0, 1) => "bfmls",
                (0, _) => return None,
                (_, 0) => "fmla",
                (_, 1) => "fmls",
                (_, 2) => "fnmla",
                _ => "fnmls",
            };
            let size = ['h', 'h', 's', 'd'][size as usize];
            let (p, m) = (w.bits(10, 3), w.m());
            op(
                name,
                format!("z{d}.{size}, p{p}/m, z{n}.{size}, z{m}.{size}"),
            )
        }
        _ => None,
    }
}
