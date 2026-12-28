//! Text geometry transaction, docs/console/contract.md §§1.5 and 3.
use super::*;
use crate::syscall::errno::{EBUSY, EFAULT, EINVAL, ENODEV, ENOMEM};
use crate::syscall::userptr::{copy_from_user, copy_to_user, read_user_bytes, write_user_bytes};
use alloc::sync::Arc;
use raster::Typeface;

#[path = "../../../libs/libbreenix/src/console_font.rs"]
mod abi;
use abi::*;

pub(crate) fn handles(request: u64) -> bool {
    matches!(
        request,
        GIO_FONTX | PIO_FONTX | GIO_UNIMAP | PIO_UNIMAP | PIO_UNIMAPCLR | VT_FONTRESET
    )
}

pub(crate) fn changes(request: u64) -> bool {
    !matches!(request, GIO_FONTX | GIO_UNIMAP)
}

fn buffer<T: Default + Copy>(len: usize) -> Result<Vec<T>, i32> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| ENOMEM)?;
    v.resize(len, T::default());
    Ok(v)
}

fn current(index: usize) -> Result<Option<Arc<Typeface>>, i32> {
    with_grid(|c| c.vts[index].face.clone()).ok_or(EBUSY)
}

// Serialize shared layout changes without spinning with interrupts masked
// over allocation, display transitions, or signal delivery.
struct Writer;
impl Writer {
    fn acquire() -> Result<Self, i32> {
        vt::LAYOUT_WRITING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self)
            .map_err(|_| EBUSY)
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        vt::LAYOUT_WRITING.store(false, Ordering::Release);
    }
}

pub(crate) fn run(vt: usize, request: u64, arg: u64, root: bool) -> Result<i32, i32> {
    let index = vt - 1;
    let saved = current(index)?;
    let builtin = Typeface::default();
    let face = saved.as_deref().unwrap_or(&builtin);
    let next = match request {
        GIO_FONTX => {
            let mut desc = copy_from_user(arg as *const ConsoleFontDesc).map_err(|_| EFAULT)?;
            let capacity = desc.charcount;
            desc.charcount = (face.bytes().len() / 32) as u16;
            desc.charheight = face.height() as u16;
            copy_to_user(arg as *mut ConsoleFontDesc, &desc).map_err(|_| EFAULT)?;
            if capacity < desc.charcount {
                return Err(ENOMEM);
            }
            if desc.charcount != 0 {
                write_user_bytes(desc.chardata, face.bytes().as_ptr(), face.bytes().len())
                    .map_err(|_| EFAULT)?;
            }
            return Ok(0);
        }
        PIO_FONTX => {
            let desc = copy_from_user(arg as *const ConsoleFontDesc).map_err(|_| EFAULT)?;
            if !matches!(desc.charcount, 256 | 512) || !(1..=32).contains(&desc.charheight) {
                return Err(EINVAL);
            }
            let count = usize::from(desc.charcount);
            let mut data = buffer(count * 32)?;
            read_user_bytes(data.as_mut_ptr(), desc.chardata, data.len()).map_err(|_| EFAULT)?;
            Typeface::load(count, usize::from(desc.charheight), data)?
        }
        GIO_UNIMAP => {
            let mut desc = copy_from_user(arg as *const UnimapDesc).map_err(|_| EFAULT)?;
            let capacity = desc.entry_ct;
            desc.entry_ct = face.pairs().len() as u16;
            copy_to_user(arg as *mut UnimapDesc, &desc).map_err(|_| EFAULT)?;
            if capacity < desc.entry_ct {
                return Err(ENOMEM);
            }
            if desc.entry_ct != 0 {
                write_user_bytes(
                    desc.entries,
                    face.pairs().as_ptr().cast(),
                    core::mem::size_of_val(face.pairs()),
                )
                .map_err(|_| EFAULT)?;
            }
            return Ok(0);
        }
        PIO_UNIMAP | PIO_UNIMAPCLR => {
            let pairs = if request == PIO_UNIMAPCLR {
                // ioctl_kd(2) hash hints are unnecessary for the sorted table.
                copy_from_user(arg as *const UnimapInit).map_err(|_| EFAULT)?;
                Vec::new()
            } else {
                let desc = copy_from_user(arg as *const UnimapDesc).map_err(|_| EFAULT)?;
                let mut pairs = buffer::<[u16; 2]>(usize::from(desc.entry_ct))?;
                if !pairs.is_empty() {
                    read_user_bytes(
                        pairs.as_mut_ptr().cast(),
                        desc.entries,
                        core::mem::size_of_val(&pairs[..]),
                    )
                    .map_err(|_| EFAULT)?;
                }
                pairs
            };
            let mut next = if face.height() == 0 {
                Typeface::default()
            } else {
                let mut bytes = buffer(face.bytes().len())?;
                bytes.copy_from_slice(face.bytes());
                Typeface::load(bytes.len() / 32, face.height(), bytes)?
            };
            next.map(pairs)?;
            next
        }
        VT_FONTRESET => Typeface::default(),
        _ => return Err(EINVAL),
    };
    let face = vt::share_face(next).map_err(|_| ENOMEM)?;
    let selects_font = matches!(request, PIO_FONTX | VT_FONTRESET);
    if !root || !selects_font {
        // Local updates cannot hold the layout writer against a root reset.
        // Check the live layout and publish under the same console lock.
        text_up()?;
        with_grid(|c| {
            c.vts[index].set_local_face(c.layout.ok_or(ENODEV)?, selects_font, &saved, &face)
        })
        .ok_or(EBUSY)??;
        return Ok(0);
    }
    let _writer = Writer::acquire()?;
    let mut layout = layout()?;
    layout.font = face.as_deref().unwrap_or(&builtin).font(layout.width, layout.height);
    // A font load or reset sizes the grid by the size rule again (§1.5).
    layout.limit = None;
    text_up()?;
    apply(layout, Some((index, face)), || Ok(Some(hold_canvas()))).map_err(|e| e as i32)?;
    Ok(0)
}

/// `VT_RESIZE` and `VT_RESIZEX`: limit the terminals' grid to `request`
/// within the display at the current font, or return to the size rule's grid.
pub(crate) fn resize(request: super::requests::Consize) -> Result<i32, i32> {
    let _writer = Writer::acquire()?;
    let mut layout = layout()?;
    let grid = super::requests::Grid {
        natural: (layout.natural_cols(), layout.natural_rows()),
        cell: (layout.font.glyph_width(), layout.font.line_height()),
        current: (layout.cols(), layout.rows()),
    };
    layout.limit = super::requests::resize(grid, request)?;
    text_up()?;
    apply(layout, None, || Ok(Some(hold_canvas()))).map_err(|e| e as i32)?;
    Ok(0)
}

/// Give the suite's status panel the rows at the bottom of the screen: the boot runs a
/// suite. The splash may still be up. The renderer takes the new grid at its first pass
/// after it, so the splash keeps the canvas. Without `runs` the rows are the terminals' again.
pub(super) fn reserve_suite_panel(runs: bool) -> Result<(), i64> {
    let _writer = Writer::acquire()?;
    let mut layout = layout()?;
    layout.suite_panel = runs;
    apply(layout, None, || Ok(None))
}

/// The renderer runs and the splash gave way: the screen is the terminals'.
fn text_up() -> Result<(), i32> {
    if !RUNNING.load(Ordering::Acquire) || splash::is_up() {
        return Err(EBUSY);
    }
    Ok(())
}

fn layout() -> Result<Layout, i32> {
    with_grid(|c| c.layout).ok_or(EBUSY)?.ok_or(ENODEV)
}

pub(crate) fn set_mode(
    width: usize,
    height: usize,
    activate: impl FnOnce() -> Result<(), i64>,
) -> Result<(), i64> {
    let _writer = Writer::acquire()?;
    let mut layout = layout()?;
    layout.width = width;
    layout.height = height;
    layout.stride_bytes = width * 4;
    layout.bytes_per_pixel = 4;
    layout.reserved = 255;
    layout.bgr = true;
    layout.limit = None;
    if !layout.font.loaded() {
        layout.font = raster::Font::for_display(width, height);
    }
    text_up()?;
    apply(layout, None, || {
        let hold = hold_canvas();
        activate()?;
        Ok(Some(hold))
    })
}

/// The renderer takes these together before copying the first new frame.
pub(super) struct Prepared {
    layout: Layout,
    cells: Vec<grid::Cell>,
    shown: ShownRows,
    shadow: Shadow,
}

impl Prepared {
    pub(super) fn install(self, screen: &mut Screen, snapshot: &mut Snapshot) {
        screen.layout = self.layout;
        screen.shadow = self.shadow;
        screen.shown = self.shown;
        screen.panel = None;
        screen.complete = false;
        screen.cleared = false;
        snapshot.cols = self.layout.cols();
        snapshot.rows = self.layout.rows();
        snapshot.cells = self.cells;
        snapshot.fg = usize::MAX;
        #[cfg(target_arch = "x86_64")]
        SNAPSHOT_HEAP_BYTES.store(
            snapshot.cells.capacity() * core::mem::size_of::<grid::Cell>(),
            Ordering::Relaxed,
        );
    }
}

/// Change the terminals to `layout`. `activate` runs once nothing can fail any more, and
/// returns the hold that keeps the renderer off the canvas until the change is made.
fn apply(
    layout: Layout,
    change: Option<(usize, Option<Arc<Typeface>>)>,
    activate: impl FnOnce() -> Result<Option<CanvasHold>, i64>,
) -> Result<(), i64> {
    let old = self::layout()?;
    let (cols, rows) = (layout.cols(), layout.rows());
    let resized = (cols, rows) != (old.cols(), old.rows());
    // Writer excludes new spare installations until after commit.
    let mut plan = resized
        .then(|| {
            let capacities = with_grid(|c| c.vts.each_ref().map(|v| v.grid.capacity()))
                .ok_or(EBUSY)?;
            grid::Resize::prepare(&capacities, cols, rows)
        })
        .transpose()?;
    let prepared = if layout != old {
        #[cfg(target_arch = "x86_64")]
        let shadow = Shadow::new(layout.bytes()).map_err(|_| ENOMEM)?;
        #[cfg(target_arch = "aarch64")]
        let shadow = buffer(layout.bytes())?;
        let mut cells = Vec::new();
        cells.try_reserve_exact(cols * rows).map_err(|_| ENOMEM)?;
        cells.resize(cols * rows, grid::BLANK);
        Some(Prepared {
            layout,
            cells,
            shown: ShownRows::new(rows, cols).ok_or(ENOMEM)?,
            shadow,
        })
    } else {
        None
    };

    let hold = activate()?;
    // Commit after activation without further allocation or timeout.
    // The lock excludes spare installation, output, and vcs reads.
    let retired = crate::arch_without_interrupts(|| {
        let mut c = CONSOLE.lock();
        if let Some(plan) = &mut plan {
            plan.commit(c.vts.iter_mut().map(|v| &mut v.grid));
        }
        let old_face = change.and_then(|(index, face)| {
            let v = &mut c.vts[index];
            v.grid.bitmap = face.is_some();
            core::mem::replace(&mut v.face, face)
        });
        c.layout = Some(layout);
        let old_frame = prepared.and_then(|p| c.prepared.replace(p));
        (old_face, old_frame)
    });
    drop(retired);
    drop(plan);
    drop(hold);
    if resized {
        for number in 1..=vt::VT_COUNT {
            if let Some(tty) = crate::tty::driver::vt(number) {
                crate::tty::jobctl::signal_foreground(
                    &crate::tty::ctty::TtyRef::Vt(tty),
                    crate::signal::constants::SIGWINCH,
                );
            }
        }
    }
    Ok(())
}

crate::syscall::plain_data::plain_data! {
    ConsoleFontDesc { charcount, charheight, padding, chardata }
    UnimapDesc { entry_ct, padding, entries }
    UnimapInit { advised_hashsize, advised_hashstep, advised_hashlevel }
}
