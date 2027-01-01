//! The keyboard light, repeat, colour map and screen map requests on a
//! virtual terminal (docs/console/contract.md §4.1). `VT_RESIZE` and
//! `VT_RESIZEX` are the layout transaction's (`font::resize`), and the
//! blanking subcodes `TIOCLINUX`'s (`tty::vt_ioctl`).
use super::*;
use crate::syscall::errno::{EBUSY, EFAULT, EPERM};
use crate::syscall::userptr::{copy_from_user, copy_to_user};

#[path = "../../../libs/libbreenix/src/console_ioctl.rs"]
pub mod abi;
pub(crate) use abi::{TIOCL_BLANKEDSCREEN, TIOCL_BLANKSCREEN, TIOCL_UNBLANKSCREEN, VT_RESIZE, VT_RESIZEX, E_TABSZ};
use abi::{KbdRepeat, VtConsize, VtSizes, CMAP_BYTES, GIO_CMAP, GIO_SCRNMAP, GIO_UNISCRNMAP, KDGETLED, KDKBDREP, KDSETLED, PIO_CMAP, PIO_SCRNMAP, PIO_UNISCRNMAP};

/// Where a font position stands in the screen map, which has Unicode values: in the
/// private area that Linux keeps for them (ioctl_kd(2)).
const FONT: u16 = 0xf000;

/// The screen map at boot: each byte names the font position of its own value.
pub(crate) const IDENTITY_MAP: [u16; E_TABSZ] = {
    let mut map = [0; E_TABSZ];
    let mut i = 0;
    while i < E_TABSZ {
        map[i] = FONT + i as u16;
        i += 1;
    }
    map
};

pub(crate) fn handles(request: u64) -> bool {
    matches!(request, KDGETLED | KDSETLED | KDKBDREP | GIO_CMAP | PIO_CMAP | GIO_SCRNMAP | PIO_SCRNMAP | GIO_UNISCRNMAP | PIO_UNISCRNMAP | VT_RESIZE | VT_RESIZEX)
}

fn put<T: Copy>(arg: u64, value: &T) -> Result<i32, i32> {
    copy_to_user(arg as *mut T, value).map(|()| 0).map_err(|_| EFAULT)
}

fn get<T: crate::syscall::plain_data::PlainData>(arg: u64) -> Result<T, i32> {
    copy_from_user(arg as *const T).map_err(|_| EFAULT)
}

/// Run `request` on terminal `vt` (1-based). `authority` gives whether the
/// caller is root and its controlling terminal when that is a VT (1-based).
/// Requests that change what the terminals share need root; `KDSETLED`
/// needs root or the terminal as the caller's controlling terminal, as
/// `KDSETMODE` does. Reading needs only the descriptor.
pub(crate) fn run(
    vt: usize,
    request: u64,
    arg: u64,
    authority: impl FnOnce() -> Result<(bool, Option<usize>), i32>,
) -> Result<i32, i32> {
    let root_only = |authority: (bool, Option<usize>)| if authority.0 { Ok(()) } else { Err(EPERM) };
    match request {
        KDGETLED => put(arg, &keys::lights(vt)),
        KDSETLED => {
            let (root, ctty) = authority()?;
            if !root && ctty != Some(vt) {
                return Err(EPERM);
            }
            keys::set_lights(vt, arg);
            // The keyboard driver sends the new LED report from its own
            // thread, as for a switch (`vt::Effects::run`).
            if vt == super::vt::foreground() {
                crate::drivers::xhci::lock_state_changed();
            }
            Ok(0)
        }
        KDKBDREP => {
            use crate::drivers::hid_boot::{self, report::Typematic};
            let asked = get::<KbdRepeat>(arg)?;
            let now = if asked.delay >= 0 || asked.period >= 0 {
                root_only(authority()?)?;
                // Probe the answer's write-back with the caller's own bytes
                // first, so a set that will fault with EFAULT keeps the setting.
                put(arg, &asked)?;
                hid_boot::update_typematic(|t| {
                    let default = (Typematic::DEFAULT.delay_ns, Typematic::DEFAULT.period_ns);
                    let (delay_ns, period_ns) =
                        requests::typematic((t.delay_ns, t.period_ns), default, (asked.delay, asked.period));
                    Typematic { delay_ns, period_ns }
                })
            } else {
                hid_boot::typematic()
            };
            put(arg, &KbdRepeat { delay: requests::reported_ms(now.delay_ns), period: requests::reported_ms(now.period_ns) })
        }
        GIO_CMAP => {
            let palette = with_grid(|c| c.palette).ok_or(EBUSY)?;
            let mut bytes = [0u8; CMAP_BYTES];
            bytes.copy_from_slice(palette.as_flattened());
            put(arg, &bytes)
        }
        PIO_CMAP => {
            root_only(authority()?)?;
            let bytes = get::<[u8; CMAP_BYTES]>(arg)?;
            let palette: raster::Palette = core::array::from_fn(|i| [bytes[3 * i], bytes[3 * i + 1], bytes[3 * i + 2]]);
            // The render thread takes the palette with its next snapshot and redraws.
            with_grid(|c| c.palette = palette).ok_or(EBUSY)?;
            Ok(0)
        }
        GIO_SCRNMAP => {
            let map = with_grid(|c| c.screen_map).ok_or(EBUSY)?;
            put(arg, &map.map(|value| requests::font_position(value, FONT)))
        }
        GIO_UNISCRNMAP => put(arg, &with_grid(|c| c.screen_map).ok_or(EBUSY)?),
        PIO_SCRNMAP | PIO_UNISCRNMAP => {
            root_only(authority()?)?;
            let map = if request == PIO_SCRNMAP {
                get::<[u8; E_TABSZ]>(arg)?.map(|position| FONT + u16::from(position))
            } else {
                get::<[u16; E_TABSZ]>(arg)?
            };
            with_grid(|c| c.screen_map = map).ok_or(EBUSY)?;
            Ok(0)
        }
        VT_RESIZE | VT_RESIZEX => {
            root_only(authority()?)?;
            let request = if request == VT_RESIZE {
                let sizes = get::<VtSizes>(arg)?;
                requests::Consize { rows: sizes.v_rows, cols: sizes.v_cols, ..Default::default() }
            } else {
                let size = get::<VtConsize>(arg)?;
                requests::Consize {
                    rows: size.v_rows,
                    cols: size.v_cols,
                    vlin: size.v_vlin,
                    clin: size.v_clin,
                    vcol: size.v_vcol,
                    ccol: size.v_ccol,
                }
            };
            font::resize(request)
        }
        _ => Err(crate::syscall::errno::ENOTTY),
    }
}

crate::syscall::plain_data::plain_data! {
    KbdRepeat { delay, period }
    VtSizes { v_rows, v_cols, v_scrollsize }
    VtConsize { v_rows, v_cols, v_vlin, v_clin, v_vcol, v_ccol }
}
