//! Keyboard light, repeat, colour map, screen map, resize and blanking
//! requests on a virtual terminal (docs/console/contract.md §4.1). Shared with
//! the kernel. Each number and field names its source:
//!
//! - ioctl_list(2) (Debian buster): the request numbers of KDGETLED, KDSETLED,
//!   GIO_CMAP, PIO_CMAP, GIO_SCRNMAP, PIO_SCRNMAP, GIO_UNISCRNMAP, PIO_UNISCRNMAP, VT_RESIZE, and VT_RESIZEX.
//! - ioctl_kd(2): the LED bits, the 48-byte colour map and the screen map.
//! - ioctl_vt(2): `struct vt_sizes` and `struct vt_consize`.
//! - KDKBDREP is named by kbdrate(8), but no man page gives its number or
//!   `struct kbd_repeat`: the number, field order and millisecond units are a
//!   black-box capture of kbd's kbdrate, recorded in
//!   docs/console/requests-capture.txt (DEV-436(2)).
//! - TIOCLINUX subcodes 4 and 10 are console_ioctl(4) (Debian buster).
//!   TIOCLINUX(2const) lists TIOCL_BLANKSCREEN and TIOCL_BLANKEDSCREEN fifth
//!   and sixth after its explicit `subcode=9`, before its explicit
//!   `subcode=16`, so 14 and 15; the same capture shows util-linux setterm
//!   sending 14 for `--blank force` and 15 for `--blank`.

pub const KDGETLED: u64 = 0x4b31;
pub const KDSETLED: u64 = 0x4b32;
/// ioctl_kd(2) LED bits.
pub const LED_SCR: u8 = 0x01;
pub const LED_NUM: u8 = 0x02;
pub const LED_CAP: u8 = 0x04;

pub const KDKBDREP: u64 = 0x4b52;

pub const GIO_CMAP: u64 = 0x4b70;
pub const PIO_CMAP: u64 = 0x4b71;
/// ioctl_kd(2): red, green and blue for each of the 16 colours.
pub const CMAP_BYTES: usize = 48;

pub const GIO_SCRNMAP: u64 = 0x4b40;
pub const PIO_SCRNMAP: u64 = 0x4b41;
/// The same map with a Unicode value for each byte (ioctl_kd(2)).
pub const GIO_UNISCRNMAP: u64 = 0x4b69;
pub const PIO_UNISCRNMAP: u64 = 0x4b6a;
/// E_TABSZ: the screen map has one font position per byte value (ioctl_kd(2)).
pub const E_TABSZ: usize = 256;

pub const VT_RESIZE: u64 = 0x5609;
pub const VT_RESIZEX: u64 = 0x560a;

pub const TIOCLINUX: u64 = 0x541c;
pub const TIOCL_UNBLANKSCREEN: u8 = 4;
pub const TIOCL_BLANKSCREEN: u8 = 14;
pub const TIOCL_BLANKEDSCREEN: u8 = 15;

/// kbdrate's capture: two ints, the delay then the period, in milliseconds.
/// A negative field asks for the current value.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct KbdRepeat {
    pub delay: i32,
    pub period: i32,
}

/// ioctl_vt(2) `struct vt_sizes`.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct VtSizes {
    pub v_rows: u16,
    pub v_cols: u16,
    /// "no longer used"
    pub v_scrollsize: u16,
}

/// ioctl_vt(2) `struct vt_consize`. A field of 0 means no change.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct VtConsize {
    pub v_rows: u16,
    pub v_cols: u16,
    /// Pixel rows on the screen.
    pub v_vlin: u16,
    /// Pixel rows per character.
    pub v_clin: u16,
    /// Pixel columns on the screen.
    pub v_vcol: u16,
    /// Pixel columns per character.
    pub v_ccol: u16,
}
