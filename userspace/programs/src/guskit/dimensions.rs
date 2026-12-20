//! Logical document limits and initial client size.
/// The rows of a window the menu, the tools and the palette take, at least.
const TOOLS: usize = 176;
// The largest client permitted by the window ABI, at scale 1, minus the tools.
pub const MAX_WIDTH: usize = libbreenix::window::abi::limits::MAX_DIMENSION as usize;
pub const MAX_HEIGHT: usize = MAX_WIDTH - TOOLS;

pub fn initial_window(screen_width: u32, screen_height: u32, scale: u32) -> (u32, u32) {
    let scale = scale.max(1);
    // CURRENT_MODE reports device dimensions. Leave room for the desktop's bars and the
    // window's own frame, then a tenth of the rest free.
    const DESKTOP: (u32, u32) = (4, 100);
    let width = (screen_width / scale).saturating_sub(DESKTOP.0) * 9 / 10;
    let height = (screen_height / scale).saturating_sub(DESKTOP.1) * 9 / 10;
    (width.max(800).min(MAX_WIDTH as u32 / scale) * scale,
     height.max(600).min(MAX_WIDTH as u32 / scale) * scale)
}
