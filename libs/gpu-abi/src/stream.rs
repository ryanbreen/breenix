//! The command stream that `SUBMIT` carries, and its check, which the kernel runs over a submission before anything
//! of it reaches the device.
//!
//! Both are BreenGL's ([`crate::breengel`]), so that a program and the kernel go by one text. Here is what Breenix
//! has besides: the command [`cmd::PROBE`], whose pipeline nothing else draws with, and a smaller
//! [`limits::PIXEL`](crate::limits::PIXEL). `docs/gui/gpu-abi.md` has the layouts and the rules.

use crate::breengel::stream as shared;
#[cfg(feature = "alloc")]
use crate::limits;
use crate::pipeline;
pub use shared::{clip, clipped, copy_overlaps, encode, Plan, Refusal, Resolver, SourceInfo, TargetInfo, Words};

/// Command codes.
pub mod cmd {
    pub use super::shared::cmd::*;
    /// `[PROBE, 24, routine, word, x0, y0, x1, y1, operand * 16]`: an integer routine of the device, whose result
    /// `word` goes into each pixel of the rectangle.
    pub const PROBE: u32 = 7;
}

/// Why a stream was refused (`Submit::error`).
pub mod error {
    pub use super::shared::error::*;
    /// A routine, a word, or an operand that `PROBE` does not have.
    pub const BAD_PROBE: u32 = 18;
}

/// The steps of work of one pixel of a pipeline (of a texel for `BOX_FILTER`, and of a crossing for `COVERAGE_SPANS`), so that
/// no stream that the limits let through comes near the watchdog's time (`docs/gui/gpu-abi.md`).
///
/// With [`profile::PAINTS`](crate::profile::PAINTS) the device is VirGL, which was measured: it is what BreenGL's other
/// systems count, or more where VirGL takes longer. The other devices were not measured, and have estimates that are high.
pub fn steps(pipe: u32, paints: bool) -> Option<u64> {
    use pipeline as p;
    let shared = crate::draw::steps(pipe);
    match pipe {
        p::GRADIENT_V if paints => Some(32),
        p::BITMAP_TEXT | p::LINE if paints => Some(8),
        _ if paints => shared,
        p::OVER | p::OVER_STRAIGHT => Some(128),
        p::COVERAGE | p::BITMAP_TEXT => Some(256),
        p::BOX_FILTER => Some(512),
        p::CIRCLE_FILL | p::CIRCLE_OUTLINE => Some(2048),
        p::ROUNDED_RECT | p::TRIANGLE => Some(4096),
        p::COPY_SCALED | p::NEAREST_SCALED | p::LINE | p::COVERAGE_SPANS => Some(8192),
        p::GRADIENT_V => Some(32_768),
        _ => shared,
    }
}
/// What a rectangle counts beside that for each texel or crossing of its deepest pixel: the GPU of VirGL's host waits for one
/// of them before it comes to the next. The estimates of the other devices have room for it.
pub fn depth(pipe: u32, paints: bool) -> u64 {
    match pipe {
        pipeline::BOX_FILTER if paints => 32,
        pipeline::COVERAGE_SPANS if paints => 2048,
        _ => 0,
    }
}

/// What Breenix's check has of its own. `PAINTS` says whether the backend draws `PAINT` and `CLIP`.
#[cfg(feature = "alloc")]
struct Breenix<const PAINTS: bool>;
#[cfg(feature = "alloc")]
impl<const PAINTS: bool> shared::Rules for Breenix<PAINTS> {
    const PIXEL: u64 = limits::PIXEL;
    const PAINTS: bool = PAINTS;
    fn steps(pipe: u32) -> Option<u64> {
        steps(pipe, PAINTS)
    }
    fn depth(pipe: u32) -> u64 {
        depth(pipe, PAINTS)
    }
    const PIPELINES: u32 = if PAINTS { pipeline::COUNT } else { pipeline::SHARED };
    const OWN_PIPELINE: Option<u32> = Some(pipeline::PROBE_INT);
    fn command(code: u32, length: usize, has_target: bool, word: &dyn Fn(usize) -> u32) -> Result<([i32; 4], u64), u32> {
        if code != cmd::PROBE {
            return Err(error::UNKNOWN_COMMAND);
        }
        if length != 24 {
            return Err(error::BAD_LENGTH);
        }
        if !has_target {
            return Err(error::NO_TARGET);
        }
        if !crate::probe::valid(word(2), word(3), &core::array::from_fn(|i| word(8 + i))) {
            return Err(error::BAD_PROBE);
        }
        Ok((core::array::from_fn(|i| word(4 + i) as i32), crate::probe::STEPS))
    }
}

/// Check `words` and return its plan, or the first refusal. This is the check of a backend without
/// [`profile::PAINTS`](crate::profile::PAINTS).
#[cfg(feature = "alloc")]
pub fn validate(words: &(impl Words + ?Sized), resolver: &impl Resolver) -> Result<Plan, Refusal> {
    shared::walk_by::<Breenix<false>>(words, resolver, shared::Blending::Apart, &mut ())
}

/// The same check for a backend with [`profile::PAINTS`](crate::profile::PAINTS).
#[cfg(feature = "alloc")]
pub fn validate_paints(words: &(impl Words + ?Sized), resolver: &impl Resolver) -> Result<Plan, Refusal> {
    shared::walk_by::<Breenix<true>>(words, resolver, shared::Blending::Apart, &mut ())
}

/// A `COPY`'s rectangle, which the check found inside its source, `[sx, sx + w) x [sy, sy + h)` clipped to a `source`
/// sized resource, then, anchored at `(dx, dy)`, to a `destination` sized one. Returns `(sx, sy, w, h, dx, dy)`, or no
/// rectangle when the clipped one is empty. A translator's resource can be smaller than the one that was named.
pub fn copy_clip(r: [u32; 6], source: [u32; 2], destination: [u32; 2]) -> Option<[u32; 6]> {
    let [w, h] = [0, 1].map(|k| r[2 + k].min(source[k].saturating_sub(r[k])));
    shared::copy_clip([r[0], r[1], w, h, r[4], r[5]], destination)
}

/// A `DRAW_SAMPLED` instance `(x0, y0, x1, y1, sx, sy)` clipped to a `width` x `height`
/// target and to the footprint of a `tw` x `th` texture placed so pixel `(x0, y0)` reads
/// texel `(sx, sy)`, or no rectangle when the clipped one is empty.
pub fn sampled_clip(i: [i32; 6], width: u32, height: u32, tw: u32, th: u32) -> Option<[u32; 4]> {
    let [x0, y0, x1, y1, sx, sy] = i.map(|v| v as i64);
    let fx0 = x0 - sx;
    let fy0 = y0 - sy;
    let x0 = x0.max(fx0).clamp(0, width as i64);
    let y0 = y0.max(fy0).clamp(0, height as i64);
    let x1 = x1.min(fx0 + tw as i64).clamp(0, width as i64);
    let y1 = y1.min(fy0 + th as i64).clamp(0, height as i64);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}


#[cfg(all(test, feature = "alloc"))]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    struct Resources;
    impl Resolver for Resources {
        fn target(&self, _: u64) -> Option<TargetInfo> {
            Some(TargetInfo { width: 16384, height: 3, invalid: false, format: 0 })
        }
        fn source(&self, _: u64) -> Option<SourceInfo> {
            None
        }
        fn buffer_size(&self, _: u64) -> Option<u64> {
            None
        }
        fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] {
            unreachable!()
        }
    }
    fn probe(s: &mut Vec<u32>, r: [u32; 4]) {
        s.extend([cmd::PROBE, 24, 0, 0]);
        s.extend(r);
        s.extend([0; 16]);
    }

    #[test]
    fn clips_keep_to_a_source_that_is_smaller_than_the_named_one() {
        assert_eq!(copy_clip([2, 3, 10, 10, 1, 1], [8, 20], [6, 100]), Some([2, 3, 5, 10, 1, 1]));
        assert_eq!(copy_clip([8, 3, 10, 10, 1, 1], [8, 20], [6, 100]), None);
        assert_eq!(copy_clip([u32::MAX, 0, u32::MAX, 1, 0, 0], [8, 8], [8, 8]), None);
        assert_eq!(sampled_clip([-100, -100, 100, 100, -98, -103], 64, 32, 10, 6), Some([0, 3, 8, 9]));
        assert_eq!(sampled_clip([60, 30, 70, 40, 0, 0], 64, 32, 10, 6), Some([60, 30, 64, 32]));
        assert_eq!(sampled_clip([0, 0, 4, 4, 10, 0], 64, 32, 10, 6), None);
        assert_eq!(sampled_clip([i32::MIN, i32::MIN, i32::MAX, i32::MAX, i32::MAX, i32::MAX], 64, 32, 10, 6), None);
    }

    #[test]
    fn a_probe_is_clipped_and_counted_and_nothing_else_has_its_pipeline() {
        let mut s = Vec::new();
        encode::begin(&mut s, 1);
        s.extend([cmd::SCISSOR, 6, 3, 1, 10, 3]);
        probe(&mut s, [0, 0, 16384, 3]);
        let plan = validate(&s[..], &Resources).unwrap();
        assert_eq!((plan.draws, plan.instances, plan.area, plan.drawn, plan.estimate), (1, 1, 14, 1, 14 * crate::probe::STEPS));
        let after = s.len();
        encode::draw(&mut s, pipeline::PROBE_INT, 0, &[[0, 0, 1, 1]]);
        assert_eq!(validate(&s[..], &Resources), Err(Refusal { index: 3, error: error::WRONG_COMMAND }));
        s.truncate(after);
        crate::draw::encode(&mut s, pipeline::PROBE_INT, 0, 0, 0, 0, &[crate::draw::Instance { rect: [0, 0, 1, 1], params: [0; 16] }]);
        assert_eq!(validate(&s[..], &Resources), Err(Refusal { index: 3, error: error::BAD_PIPELINE }));
        assert_eq!(validate(&vec![cmd::PROBE, 24][..], &Resources).unwrap_err().error, error::TRUNCATED);
    }

    #[test]
    fn probe_work_limit_is_exact_and_invalid_operands_are_refused() {
        // Two rows of 16384 pixels are 2^31 steps. Two commands, an instance, and a pass take nine of the pixels.
        let mut s = Vec::new();
        encode::begin(&mut s, 1);
        probe(&mut s, [0, 0, 16384, 1]);
        let plan = validate(&s[..], &Resources).unwrap();
        assert_eq!((plan.estimate, plan.overhead), (1 << 30, limits::PASS + 2 * limits::COMMAND + limits::INSTANCE));
        probe(&mut s, [0, 1, 16375, 2]);
        assert!(validate(&s[..], &Resources).is_ok());
        s.truncate(28);
        probe(&mut s, [0, 1, 16376, 2]);
        assert_eq!(validate(&s[..], &Resources), Err(Refusal { index: 2, error: error::WORK_LIMIT }));
        for (word, wrong) in [(6, 25), (27, 1)] {
            s.truncate(28);
            let was = core::mem::replace(&mut s[word], wrong);
            assert_eq!(validate(&s[..], &Resources), Err(Refusal { index: 1, error: error::BAD_PROBE }));
            s[word] = was;
        }
    }
}
