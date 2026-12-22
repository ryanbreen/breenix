//! Logical document limits and initial client size.
/// The rows of a window the menu, the tools and the palette take, at least.
const TOOLS: usize = 176;
// The largest client permitted by the window ABI, at scale 1, minus the tools.
pub const MAX_WIDTH: usize = libbreenix::window::abi::limits::MAX_DIMENSION as usize;
pub const MAX_HEIGHT: usize = MAX_WIDTH - TOOLS;
/// The smallest client the first window gets, in logical pixels: the palette and the picker
/// fit in it under the 3 looks.
pub const MIN_WIDTH: u32 = 800;
pub const MIN_HEIGHT: u32 = 600;

/// The first window's client size on a screen of that size in device pixels. `chrome` is the
/// logical width and height the desktop's bars and the window's frame take
/// (`Look::chrome_room`, in `room.rs`); a tenth of what they leave stays free.
pub fn initial_window(screen_width: u32, screen_height: u32, scale: u32, chrome: [u32; 2]) -> (u32, u32) {
    let scale = scale.max(1);
    // CURRENT_MODE reports device dimensions.
    let width = (screen_width / scale).saturating_sub(chrome[0]) * 9 / 10;
    let height = (screen_height / scale).saturating_sub(chrome[1]) * 9 / 10;
    (width.max(MIN_WIDTH).min(MAX_WIDTH as u32 / scale) * scale,
     height.max(MIN_HEIGHT).min(MAX_WIDTH as u32 / scale) * scale)
}
