//! Device rectangles derived from Gus Kit's logical content layout.
//!
//! The palette's sizes follow the look's grid: the toolkit theme's content inset is one step
//! and its spacing the gap between neighbouring controls, and a control row is three steps.
//! The brush radii are drawing sizes in image pixels.
//! The tools, the brush sizes, and the colour well sit in a palette down the window's left
//! edge; the image takes the rest, below a one-row status line. The well opens the picker over
//! the image: the hue bar, the saturation and value square, the preset swatches, and the recent
//! colours, sized from the same grid and kept inside the window's current client, so a resize
//! lays it out again.
use super::dimensions::{MIN_HEIGHT, MIN_WIDTH};
use libbui::{widget::menu_bar::MENU_BAR_HEIGHT, Rect, Theme};

/// The look's grid, in logical units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    /// One step of the grid.
    pub step: i32,
    /// The gap between two neighbouring controls.
    pub gap: i32,
    /// A control row's height.
    pub row: i32,
}
impl Grid {
    pub fn of(theme: &Theme) -> Self {
        let step = theme.content_inset.max(1);
        Self { step, gap: theme.spacing.max(0), row: 3 * step }
    }
}

/// The brush and eraser radii, in image pixels, that the three sizes paint.
pub const BRUSH_RADII: [i32; 3] = [2, 5, 10];
/// Swatches per row in the colour grids.
const SWATCH_COLUMNS: i32 = 4;
/// The hues the bar offers: it is at least this many device pixels wide, so that each has a
/// column.
const HUES: i32 = 360;

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub scale: i32,
    pub grid: Grid,
    /// The palette down the left edge, to the window's foot.
    pub sidebar: Rect,
    pub tools_header: Rect,
    pub tools: [Rect; 7],
    /// Each tool's icon square, inside its row.
    pub tool_icons: [Rect; 7],
    pub sizes_header: Rect,
    pub sizes: [Rect; 3],
    pub colors_header: Rect,
    /// The current colour; a press opens or closes the picker.
    pub well: Rect,
    /// The picker that opens beside the well, and in it the hue bar, the square, a preview of
    /// the colour chosen, the preset swatches, and the recent colours.
    pub popover: Rect,
    pub presets_label: Rect,
    pub presets: [Rect; 16],
    pub recent_label: Rect,
    pub recent: [Rect; 8],
    pub palette: Rect,
    pub hue: Rect,
    pub sv: Rect,
    pub preview: Rect,
    pub status: Rect,
    pub picker: Rect,
    pub session: Rect,
    pub session_title: Rect,
    pub address_label: Rect,
    pub address: Rect,
    pub name_label: Rect,
    pub name: Rect,
    pub session_status: Rect,
    pub confirm: Rect,
    pub confirm_label: Rect,
    pub canvas_x: i32,
    pub canvas_y: i32,
    /// The backdrop kept right of and below the image's view.
    pub margin: i32,
    /// A hairline's width: the toolkit's border, at the display's scale.
    pub line: i32,
}
impl Layout {
    /// The layout of the smallest client a first window gets.
    pub fn new(scale: u32) -> Self { Self::for_client(scale, MIN_WIDTH * scale, MIN_HEIGHT * scale) }
    /// The layout of a client of that size in device pixels, in the session's look.
    pub fn for_client(scale: u32, width: u32, height: u32) -> Self { Self::with_theme(scale, Theme::active(), width, height) }
    pub fn with_theme(scale: u32, theme: &Theme, width: u32, height: u32) -> Self {
        let g = Grid::of(theme);
        let (step, gap, row) = (g.step, g.gap, g.row);
        let scale = scale.max(1) as i32;
        // The client in logical pixels.
        let (client_w, client_h) = (width as i32 / scale, height as i32 / scale);
        let r = |x, y, w, h| Rect::new(x * scale, y * scale, w * scale, h * scale);
        let top = MENU_BAR_HEIGHT;
        // The palette is sixteen steps wide; its controls keep one step from each side.
        let side = 16 * step;
        let (left, inner) = (step, side - 2 * step);
        let header = 2 * step;
        let mut y = top + step;
        let tools_header = r(left, y, inner, header);
        y += header;
        let tools = core::array::from_fn(|i| r(left, y + i as i32 * (row + gap), inner, row));
        let icon = 2 * step;
        let tool_icons = core::array::from_fn(|i| r(left + (row - icon) / 2, y + i as i32 * (row + gap) + (row - icon) / 2, icon, icon));
        y += 7 * row + 6 * gap + step;
        let sizes_header = r(left, y, inner, header);
        y += header;
        // Each size shows the disc it paints: four steps, or the largest disc and a gap round it.
        let size_w = (inner - 2 * gap) / 3;
        let size_h = (4 * step).max(2 * BRUSH_RADII[2] + 1 + 2 * gap);
        let sizes = core::array::from_fn(|i| r(left + i as i32 * (size_w + gap), y, size_w, size_h));
        y += size_h + step;
        let colors_header = r(left, y, inner, header);
        y += header;
        let well = r(left, y, inner, row);
        // The picker: the hue bar across its top; under it the square, and beside the square a
        // column as wide as the palette's controls with the preview, the sixteen presets, and
        // the eight recent colours, in rows of four.
        let swatch_w = (inner - (SWATCH_COLUMNS - 1) * gap) / SWATCH_COLUMNS;
        let swatch_h = header;
        let rows = |n: i32| n * (swatch_h + gap) - gap;
        let column = row + gap + header + rows(4) + step + header + rows(2);
        // The bar is as wide as the square and the column, and divisible by three, so a third
        // of it is exactly hue 120. At its widest the square is as tall as the column. The bar
        // narrows to what the client leaves right of the palette, a step from its edge, and
        // keeps at least a device column for each of the 360 hues and a square as wide as the
        // column. The square takes what the bar leaves beside the column.
        let up = |n: i32| n + (3 - n.rem_euclid(3)) % 3;
        let ideal = up((column + step + inner).max(HUES));
        let room = client_w - (side + step) - 3 * step;
        let least = up(((HUES + scale - 1) / scale).max(2 * inner + step));
        let bar = ideal.min(room - room.rem_euclid(3)).max(least);
        let side_sv = bar - step - inner;
        let (pw, ph) = (bar + 2 * step, step + header + step + side_sv.max(column) + step);
        // It opens one step right of the palette, level with the well, and rises as far as it
        // must to stay inside the client. A client too narrow for it beside the palette has it
        // over the palette's right edge instead.
        let px = (side + step).min(client_w - step - pw).max(step);
        let py = y.min(client_h - step - ph).max(top + step);
        let (x0, hue_y) = (px + step, py + step);
        let sv_y = hue_y + header + step;
        let (hue, sv) = (r(x0, hue_y, bar, header), r(x0, sv_y, side_sv, side_sv));
        let cx = x0 + side_sv + step;
        let preview = r(cx, sv_y, inner, row);
        let grid = |y: i32, i: usize| {
            let (column, line) = (i as i32 % SWATCH_COLUMNS, i as i32 / SWATCH_COLUMNS);
            r(cx + column * (swatch_w + gap), y + line * (swatch_h + gap), swatch_w, swatch_h)
        };
        let mut y = sv_y + row + gap;
        let presets_label = r(cx, y, inner, header);
        y += header;
        let presets = core::array::from_fn(|i| grid(y, i));
        y += rows(4) + step;
        let recent_label = r(cx, y, inner, header);
        y += header;
        let recent = core::array::from_fn(|i| grid(y, i));
        let popover = r(px, py, pw, ph);
        let palette = r(x0, hue_y, bar, sv_y + side_sv - hue_y);
        let canvas_x = side + step;
        Self {
            scale, grid: g,
            sidebar: r(0, top, side, 4096),
            tools_header, tools, tool_icons, sizes_header, sizes, colors_header, well,
            popover, presets_label, presets, recent_label, recent, palette, hue, sv, preview,
            status: r(canvas_x, top, 4096, row),
            picker: r(150, 100, 500, 400),
            session: r(220, 200, 360, 180), session_title: r(230, 210, 340, 20),
            address_label: r(230, 230, 340, 20), address: r(270, 250, 300, 24),
            name_label: r(230, 280, 340, 20), name: r(270, 300, 300, 24),
            session_status: r(230, 340, 340, 30),
            confirm: r(180, 220, 440, 64), confirm_label: r(190, 242, 420, 20),
            canvas_x: canvas_x * scale,
            canvas_y: (top + row) * scale,
            margin: step * scale,
            line: theme.border_width.max(1) * scale,
        }
    }
    pub fn logical(&self, r: Rect) -> Rect {
        Rect::new(r.x / self.scale, r.y / self.scale, r.w / self.scale, r.h / self.scale)
    }
    pub fn canvas(&self, width: usize, height: usize) -> Rect {
        self.canvas_part(0, 0, width as i32, height as i32)
    }
    /// Where a part of the image lies in the window.
    pub fn canvas_part(&self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(self.canvas_x + x * self.scale, self.canvas_y + y * self.scale, w * self.scale, h * self.scale)
    }
    /// The part of a window of that size that shows the image.
    pub fn view(&self, width: i32, height: i32) -> Rect {
        Rect::new(self.canvas_x, self.canvas_y, (width - self.canvas_x - self.margin).max(0), (height - self.canvas_y - self.margin).max(0))
    }
    pub fn content_size(&self, width: u32, height: u32) -> (usize, usize) {
        let (view, scale) = (self.view(width as i32, height as i32), self.scale as u32);
        ((view.w as u32).div_ceil(scale) as usize, (view.h as u32).div_ceil(scale) as usize)
    }
    pub fn point(&self, x: i32, y: i32, width: usize, height: usize) -> Option<(i32, i32)> {
        let r = self.canvas(width, height);
        r.contains(x, y).then_some(((x - r.x) / self.scale, (y - r.y) / self.scale))
    }
    /// The hue under a device column of the bar: device pixels, so a finer display offers
    /// finer hues, and each of the 360 hues has a column at scale 1 and 2.
    pub fn hue_at(&self, x: i32) -> u16 {
        super::node::hue_at((x - self.hue.x) as usize, self.hue.w as usize)
    }
    pub fn sv_at(&self, x: i32, y: i32) -> (u8, u8) {
        super::node::sv_at((x - self.sv.x) as usize, (y - self.sv.y) as usize, self.sv.w as usize)
    }
    /// The rows the palette's controls take, from the menu bar down, in device pixels: what a
    /// change of tool, size or colour repaints.
    pub fn controls(&self) -> Rect {
        let bottom = self.well.y + self.well.h + self.grid.step * self.scale;
        Rect::new(0, self.sidebar.y, self.sidebar.w, bottom - self.sidebar.y)
    }
}
