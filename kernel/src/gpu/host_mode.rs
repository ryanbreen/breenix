//! The display mode that QEMU's launcher asks for: `-fw_cfg name=opt/breenix/resolution`.
use gpu_abi::Mode;

/// A side from 480 pixels, the least a desktop fits in, to the largest a window may have, so that
/// a window can fill the screen.
const SIDES: core::ops::RangeInclusive<u32> = 480..=8192;

/// The mode of `WIDTHxHEIGHT@SCALE`. Without a scale it is 2 from 2560 pixels wide and 1 below,
/// as for the panel's own two modes.
pub fn parse(text: &str) -> Option<Mode> {
    let (size, scale) = match text.trim().split_once('@') {
        Some((size, scale)) => (size, Some(scale.parse().ok()?)),
        None => (text.trim(), None),
    };
    let (width, height) = size.split_once('x')?;
    let (width, height): (u32, u32) = (width.parse().ok()?, height.parse().ok()?);
    let scale = scale.unwrap_or(if width >= 2560 { 2 } else { 1 });
    (SIDES.contains(&width) && SIDES.contains(&height) && (1..=2).contains(&scale))
        .then_some(Mode { width, height, scale, reserved: 0 })
}
