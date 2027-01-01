//! The decisions behind the keyboard light, repeat and resize requests
//! (docs/console/contract.md §4.1), free of kernel state so the host tests in
//! tools/console-host-tests run them. Wire numbers and layouts are in
//! libs/libbreenix/src/console_ioctl.rs, which names each one's source.

const EINVAL: i32 = 22;

/// ioctl_kd(2) LED bits: Scroll Lock 0x01, Num Lock 0x02, Caps Lock 0x04.
const LED_SCR: u8 = 0x01;
const LED_NUM: u8 = 0x02;
const LED_CAP: u8 = 0x04;

/// `KDSETLED`'s argument: the lights to show, or no override when a bit
/// above the low three is set, which returns the lights to the lock flags (ioctl_kd(2)).
pub fn led_override(arg: u64) -> Option<u8> {
    (arg <= 7).then_some(arg as u8)
}

/// The lock flags as ioctl_kd(2) LED bits.
pub fn lock_lights(caps: bool, num: bool, scroll: bool) -> u8 {
    (if caps { LED_CAP } else { 0 }) | (if num { LED_NUM } else { 0 }) | (if scroll { LED_SCR } else { 0 })
}

/// ioctl_kd(2) LED bits as the HID boot keyboard's LED output report orders
/// them (HID 1.11 Appendix B.1: Num Lock bit 0, Caps Lock bit 1, Scroll Lock bit 2).
pub fn hid_report(lights: u8) -> u8 {
    u8::from(lights & LED_NUM != 0) | u8::from(lights & LED_CAP != 0) << 1 | u8::from(lights & LED_SCR != 0) << 2
}

/// The font position that a value of the screen map stands for: one of the area at
/// `font`, or the value itself, as the fonts hold Latin-1 in order. 0 for any other.
pub fn font_position(value: u16, font: u16) -> u8 {
    u8::try_from(value).or_else(|_| u8::try_from(value.wrapping_sub(font))).unwrap_or(0)
}

const NS_PER_MS: u64 = 1_000_000;

/// `KDKBDREP`: the keyboard's (delay, period) in nanoseconds after a request
/// in milliseconds. A negative field leaves that setting as it is, so
/// (-1, -1) only asks, and so does a field equal to the setting as reported
/// in whole milliseconds. A field equal to the boot default as reported
/// takes the default exactly: requests set only whole milliseconds, so the
/// default is the one setting a report rounds, and writing back a saved
/// report restores it exactly even after other sets. A period of 0 turns
/// repeating off.
pub fn typematic(current_ns: (u64, u64), default_ns: (u64, u64), request_ms: (i32, i32)) -> (u64, u64) {
    let field = |ms: i32, ns: u64, default: u64| match u64::try_from(ms) {
        Ok(ms) if ms == ns / NS_PER_MS => ns,
        Ok(ms) if ms == default / NS_PER_MS => default,
        Ok(ms) => ms * NS_PER_MS,
        Err(_) => ns,
    };
    (field(request_ms.0, current_ns.0, default_ns.0), field(request_ms.1, current_ns.1, default_ns.1))
}

/// A setting in nanoseconds as `KDKBDREP` reports it, in whole milliseconds.
pub fn reported_ms(ns: u64) -> i32 {
    i32::try_from(ns / NS_PER_MS).unwrap_or(i32::MAX)
}

/// The text grid `VT_RESIZE` and `VT_RESIZEX` work against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    /// The size rule's columns and rows for the display and font (contract §2).
    pub natural: (usize, usize),
    /// The cell's width and height in pixels.
    pub cell: (usize, usize),
    /// The grid in force now.
    pub current: (usize, usize),
}

/// ioctl_vt(2)'s `struct vt_consize` fields, in its order; `VT_RESIZE`'s
/// `struct vt_sizes` is the first two fields, the others 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Consize {
    pub rows: u16,
    pub cols: u16,
    pub vlin: u16,
    pub clin: u16,
    pub vcol: u16,
    pub ccol: u16,
}

/// The grid limit a resize asks for: a result without a limit restores the size
/// rule's grid. A field of 0 leaves that size as it is (ioctl_vt(2)). The request does not change the
/// mode (ioctl_vt(2)), so a character size must be the font's cell, and a
/// screen size given with a count must hold exactly that many cells. The grid
/// must fit the display at the font: EINVAL otherwise, and for an empty grid.
pub fn resize(grid: Grid, request: Consize) -> Result<Option<(usize, usize)>, i32> {
    let axis = |count: u16, pixels: u16, cell: u16, cell_size: usize, current: usize, natural: usize| {
        if cell != 0 && usize::from(cell) != cell_size {
            return Err(EINVAL);
        }
        let from_pixels = (pixels != 0).then(|| usize::from(pixels) / cell_size);
        let count = match (count, from_pixels) {
            (0, Some(n)) => n,
            (0, None) => current,
            (n, Some(m)) if usize::from(n) != m => return Err(EINVAL),
            (n, _) => usize::from(n),
        };
        if count == 0 || count > natural {
            return Err(EINVAL);
        }
        Ok(count)
    };
    let cols = axis(request.cols, request.vcol, request.ccol, grid.cell.0, grid.current.0, grid.natural.0)?;
    let rows = axis(request.rows, request.vlin, request.clin, grid.cell.1, grid.current.1, grid.natural.1)?;
    Ok(((cols, rows) != grid.natural).then_some((cols, rows)))
}
