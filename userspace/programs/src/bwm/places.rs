//! What the kernel's window list says of each window's place on the desktop.
use super::*;
use libbreenix::window::abi::geometry_flags;
use std::sync::atomic::Ordering::Relaxed;

/// The windows of `layers` with nothing of their client on the screen.
fn covered(layers: &[Layer]) -> Vec<u64> {
    let screen = ui().mode;
    compositor::covered(layers, [screen.width as i32, (screen.height - px(look().appbar_height)) as i32], pxi(1))
}

/// Publish the windows' places again if the frame about to be composed, of `layers`, covers or
/// uncovers one: a menu, a new size, or another display mode can.
pub(super) fn publish_covered(windows: &[Window], stack: &Stack, layers: &[Layer]) {
    let covered = covered(layers);
    if windows.iter().any(|w| w.covered.load(Relaxed) != covered.contains(&w.window_id)) {
        update_kernel_z_order(windows, stack);
    }
}

/// Publish each window's place: its content position, its stacking (z from the bottom),
/// whether it is shown or minimized, and whether anything of it can be seen. Called after any
/// change to them.
pub(super) fn update_kernel_z_order(windows: &[Window], stack: &Stack) {
    let mut layers = Vec::new();
    frame_layers(windows, stack, &mut layers);
    let covered = covered(&layers);
    // Clear the previous focus before publishing the next one, including when
    // discovery order differs from stacking order.
    for focused_pass in [false, true] {
        for win in windows {
            if let Some((z, minimized, focused)) = stack.state(win.window_id) {
                if focused != focused_pass { continue; }
                let flags = if minimized { geometry_flags::MINIMIZED } else { geometry_flags::VISIBLE }
                    | if focused { geometry_flags::FOCUSED } else { 0 }
                    | if covered.contains(&win.window_id) { geometry_flags::COVERED } else { 0 };
                win.covered.store(flags & geometry_flags::COVERED != 0, Relaxed);
                let _ = libbreenix::window::set_geometry(
                    win.window_id, win.content_x(), win.content_y(), z, flags,
                );
            }
        }
    }
}
