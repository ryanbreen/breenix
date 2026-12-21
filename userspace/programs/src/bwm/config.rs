use super::*;
#[path = "cursor.rs"]
pub(super) mod cursor;
pub(super) static CURSOR_VISIBLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
pub(super) fn cursor_pointer(pointer: Pointer) -> Option<Pointer> {
    cursor::choose(*CURSOR_VISIBLE.get().expect("bwm cursor policy loaded at start"),pointer)
}
#[path = "settings.rs"]
pub(super) mod settings;
pub(super) static SETTINGS: std::sync::OnceLock<settings::Settings> = std::sync::OnceLock::new();
pub(super) fn settings() -> &'static settings::Settings { SETTINGS.get().expect("bwm config loaded at start") }
/// The look bwm chose at start, which holds the chrome's sizes and colours.
pub(super) fn look() -> &'static look::Look { look::active() }
/// A chrome text size of the look, in pixels: `font.size` scales the look's sizes, which
/// its default leaves as they are.
pub(super) fn text_size(logical: f32) -> f32 {
    logical * settings().font_size / settings::Settings::default().font_size * ui().scale as f32
}


// ─── Constants ───────────────────────────────────────────────────────────────
// Chrome sizes are logical units: `px` multiplies them by the current UI scale. `look()` holds
// them; the sizes here are behaviour, not style.

/// bwm's UI scale and the bitmap font it draws chrome text with.
#[derive(Clone, Copy)]
pub(super) struct Ui {
    pub(super) scale: usize,
    pub(super) font: bitmap_font::RasterHeight,
    /// Text cell: the glyph advance, and the glyph height with its line spacing.
    pub(super) cell_w: usize,
    pub(super) cell_h: usize,
    pub(super) mode: switch_plan::Mode,
    pub(super) layout: placement::Layout,
}

impl Ui {
    pub(super) fn for_scale(width: usize, height: usize, scale: usize) -> Ui {
        let font = if scale == 2 { bitmap_font::RasterHeight::Size32 } else { bitmap_font::RasterHeight::Size16 };
        let m = bitmap_font::metrics_at(font);
        Ui { scale, font, cell_w: m.char_width, cell_h: m.line_height(),
            mode: switch_plan::Mode { width, height, scale },
            layout: placement::Layout::for_mode(width, height, scale) }
    }
}

pub(super) static UI: std::sync::RwLock<Option<Ui>> = std::sync::RwLock::new(None);

pub(super) fn ui() -> Ui {
    UI.read().expect("bwm UI lock").expect("bwm's UI scale is chosen at start")
}

pub(super) fn replace_ui(value: Ui) {
    *UI.write().expect("bwm UI lock") = Some(value);
}

/// `n` logical units in pixels.
pub(super) fn px(n: usize) -> usize {
    n * ui().scale
}

/// `n` logical units in pixels, signed.
pub(super) fn pxi(n: i32) -> i32 {
    n * ui().scale as i32
}

/// Resize grab zone width in pixels (edges and corners)
pub(super) const RESIZE_GRAB: usize = 8;

/// Maximum remembered window positions/sizes
pub(super) const MAX_DEFAULTS: usize = 16;

pub(super) fn monotonic_ms() -> Option<u64> {
    libbreenix::time::now_monotonic()
        .ok()
        .map(|ts| ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000)
}

// ─── Main ────────────────────────────────────────────────────────────────────
