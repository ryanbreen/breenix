//! Device rectangles derived from Gus Kit's logical content layout.
//!
//! The palette's sizes follow the look's grid: the toolkit theme's content inset is one step
//! and its spacing the gap between neighbouring controls, and a control row is three steps.
//! The line widths are drawing sizes in image pixels.
//! The tools, the line's sizes with the slider between them, the color well, the texture well, and for a
//! shape its styles sit in a palette down the window's left edge; the image takes the rest, below a one-row status line. The well opens the picker in a
//! popover over the image: the hue bar, the saturation and value square, the preset swatches,
//! and the recent colors, sized from the same grid. The texture well opens a popover of its own, with
//! a swatch of each texture. While the Text tool is chosen, a well with the letters' font and size takes
//! the place of the brush sizes, and opens a third popover to choose them in. The toolkit places the popover beside the
//! well and inside the window's current client, so a resize lays it out again; a client with no
//! room for its full height gets a shorter one. An image larger than its view scrolls:
//! `canvas_part` and `point` map between the image and the window through the scroll view's
//! offset, in image pixels.
use super::{canvas::textures::TEXTURES, panel::Well};
use libbui::{widget::{menu_bar::bar_height, popover::{Popover, Side}, scroll_bar::ScrollBar, scroll_view::ScrollView}, Rect, Theme};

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

/// The sizes a text comes in, in image pixels to the em: multiples of eight, the pixels of an em of the
/// pixel font.
pub const SIZES: [i32; 8] = [16, 24, 32, 48, 64, 96, 144, 240];
/// How wide a line of each of the three sizes is, in image pixels.
pub const LINES: [i32; 3] = [5, 11, 21];
/// The widths that the slider stops at: each pixel while one more shows, and then every tenth part more.
pub const WIDTHS: [i32; 32] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 17, 19, 21, 23, 25, 28, 31, 34, 38, 42, 46, 51, 56, 62, 68, 76, 88, MAX_LINE];
/// The widest line.
pub const MAX_LINE: i32 = 100;
/// Swatches per row in the full picker and among the textures.
const COLUMNS: i32 = 4;
/// Tools per row in the palette, and how many rows they fill.
const TOOLS: (i32, i32) = (3, 4);
/// Where each tool sits in the palette's grid: the one that takes what is there, those that paint freely, then the
/// shapes, and then the rest.
const TOOL_PLACES: [i32; 11] = [1, 2, 4, 5, 6, 8, 3, 9, 10, 7, 0];
/// The hues the bar offers: it is at least this many device pixels wide, so that each has a
/// column.
const HUES: i32 = 360;

/// A texture's swatch, in logical units, which are the image's pixels: large enough for two courses
/// of bricks.
const TEXTURE: (i32, i32) = (64, 48);
/// A font's name and the height of a letter size's button, in logical units, and in how many columns
/// the fonts stand.
const FONT: (i32, i32) = (136, 32);
const LETTER_H: i32 = 40;
const FONT_COLUMNS: i32 = 2;

/// What differs between the full picker and the short ones, in logical units.
struct Picker {
    /// Swatches per row.
    columns: i32,
    swatch_h: i32,
    /// The side of the saturation and value square.
    square: i32,
    /// What the square and the column beside it take, whichever is taller.
    height: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub scale: i32,
    pub grid: Grid,
    /// The window's client, in logical units, right of the sidebar with the members.
    pub client: Rect,
    /// That sidebar, down the window's left edge to its foot; it has no width where there is none.
    pub people: Rect,
    /// The palette beside it, to the window's foot.
    pub sidebar: Rect,
    pub tools_header: Rect,
    pub tools: [Rect; 11],
    pub sizes_header: Rect,
    pub sizes: [Rect; 3],
    /// Every width between the sizes and beyond them, and the card that shows the one chosen while the
    /// pointer is on any of these.
    pub slider: Rect,
    pub size_card: Rect,
    /// The font and size of a text, in the sizes' place; a click opens the fonts.
    pub letters_well: Rect,
    /// The popover that opens beside it, and in it the fonts and the letters' sizes.
    pub letters_popover: Rect,
    pub fonts: [Rect; 12],
    pub letters: [Rect; SIZES.len()],
    pub colors_header: Rect,
    /// The current colour; a click opens the picker.
    pub well: Rect,
    pub textures_header: Rect,
    /// The current texture; a click opens the textures.
    pub texture_well: Rect,
    /// A shape's three styles, for a tool that has them.
    pub styles_header: Rect,
    pub styles: [Rect; 3],
    /// The popover that opens beside the texture well, and the swatches in it.
    pub texture_popover: Rect,
    pub textures: [Rect; TEXTURES.len()],
    /// The popover that opens beside the well, and in it the hue bar, the square, a preview of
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
    pub canvas_x: i32,
    pub canvas_y: i32,
    /// The backdrop kept right of and below the image's view, with room for a scroll bar.
    pub margin: i32,
    /// The image's scroll view, in logical units, which are the image's pixels.
    pub scroll: ScrollView,
    /// A hairline's width: the toolkit's border, at the display's scale.
    pub line: i32,
}
impl Layout {
    /// The layout of a client of that size in device pixels, in the session's look.
    #[cfg(test)]
    pub fn new(scale: u32, width: u32, height: u32) -> Self { Self::with_theme(scale, Theme::active(), width, height) }
    #[cfg(test)]
    pub fn with_theme(scale: u32, theme: &Theme, width: u32, height: u32) -> Self { Self::with_people(scale, theme, 0, width, height) }
    /// The same beside a sidebar with the members so many logical units wide: all of the rest lies right of it.
    pub fn with_people(scale: u32, theme: &Theme, people: i32, width: u32, height: u32) -> Self {
        let g = Grid::of(theme);
        let (step, gap, row) = (g.step, g.gap, g.row);
        let scale = scale.max(1) as i32;
        // The client in logical pixels.
        let (client_w, client_h) = (width as i32 / scale - people, height as i32 / scale);
        let r = |x: i32, y, w, h| Rect::new((people + x) * scale, y * scale, w * scale, h * scale);
        // Content starts under the menu bar, as tall as the look makes it.
        let top = bar_height(theme);
        // The palette is sixteen steps wide; its controls keep one step from each side.
        let side = 16 * step;
        let (left, inner) = (step, side - 2 * step);
        let header = 2 * step;
        // Each size shows the disc it paints: four steps, or the largest disc and a gap round it.
        let size_h = (4 * step).max(LINES[2] + 2 * gap);
        // The tools and the styles are a gap taller than a control row, or less in a client that is too
        // short for all of the palette then.
        let rest = top + 5 * (step + header) + header + size_h + 2 * row + TOOLS.1 * gap;
        let (tool_w, tool_h) = ((inner - (TOOLS.0 - 1) * gap) / TOOLS.0, ((client_h - rest) / (TOOLS.1 + 1)).clamp(header, row + gap));
        let mut y = top + step;
        let tools_header = r(left, y, inner, header);
        y += header;
        let tools = TOOL_PLACES.map(|at| r(left + at % TOOLS.0 * (tool_w + gap), y + at / TOOLS.0 * (tool_h + gap), tool_w, tool_h));
        y += TOOLS.1 * (tool_h + gap) - gap + step;
        let sizes_header = r(left, y, inner, header);
        y += header;
        let size_w = (inner - 2 * gap) / 3;
        let sizes = core::array::from_fn(|i| r(left + i as i32 * (size_w + gap), y, size_w, size_h));
        let slider_y = y + size_h + gap;
        let slider = r(left, slider_y, inner, header);
        let card = MAX_LINE + 4 * step;
        let size_card = r(side + step, (slider_y + header - card).max(top + row), card, card);
        let letters_anchor = Rect::new(left, y, inner, size_h);
        let letters_well = r(left, y, inner, size_h);
        y = slider_y + header + step;
        let colors_header = r(left, y, inner, header);
        y += header;
        let well = r(left, y, inner, row);
        let textures_header = r(left, y + row + step, inner, header);
        let texture_anchor = Rect::new(left, y + row + step + header, inner, row);
        let texture_well = r(texture_anchor.x, texture_anchor.y, texture_anchor.w, texture_anchor.h);
        let styles_y = texture_anchor.y + row + step;
        let styles_header = r(left, styles_y, inner, header);
        let styles = core::array::from_fn(|i| r(left + i as i32 * (tool_w + gap), styles_y + header, tool_w, tool_h));
        // The picker: the hue bar across its top; under it the square, and beside the square a
        // column with the preview, the sixteen presets, and the eight recent colours.
        let rows = |n: i32, h: i32| n * (h + gap) - gap;
        let column = row + gap + header + rows(4, header) + step + header + rows(2, header);
        // The bar is as wide as the square and the column, and divisible by three, so a third
        // of it is exactly hue 120. At its widest the square is as tall as the column. The bar
        // narrows to what the client leaves beside the well, a step from its edge, and
        // keeps at least a device column for each of the 360 hues and a square as wide as the
        // column. The square takes what the bar leaves beside the column.
        let up = |n: i32| n + (3 - n.rem_euclid(3)) % 3;
        let ideal = up((column + step + inner).max(HUES));
        let room = client_w - (left + inner + Popover::GAP) - 3 * step;
        let least = up(((HUES + scale - 1) / scale).max(2 * inner + step));
        let bar = ideal.min(room - room.rem_euclid(3)).max(least);
        // The full picker's column is as wide as the palette's controls, with four swatches to a
        // row. A square taller than the column has its six rows of swatches grow to match.
        let square = bar - step - inner;
        let full = Picker { columns: COLUMNS, swatch_h: header + (square - column).max(0) / 6, square, height: square.max(column) };
        // The short ones have eight to a row, the preview beside the first label, and a square
        // as tall as that column: with swatches as tall as a control row, a header, or less.
        let short = |swatch_h: i32| {
            let height = header + rows(2, swatch_h) + step + header + swatch_h;
            Picker { columns: 2 * COLUMNS, swatch_h, square: height, height }
        };
        // It opens right of the well, centred on it as far as the status line and the client's
        // foot allow. A client too narrow for it there has it over the palette's right edge, and
        // a narrower one below the well, or above it. The tallest picker that stays inside the
        // client and off the well is the one shown, so a press on the well can close it.
        let client = Rect::new(0, 0, client_w, client_h);
        let anchor = Rect::new(left, y, inner, row);
        let place = |p: &Picker| {
            let size = (bar + 2 * step, step + header + step + p.height + step);
            beside_well("Color", anchor, size, client, top + row, theme).rect()
        };
        let clear = |p: &Picker| {
            let (panel, covered) = (place(p), place(p).intersection(anchor));
            panel.bottom() <= client_h && (covered.w == 0 || covered.h == 0)
        };
        // The last has swatches a gap shorter, for a client with only that much less room.
        let picker = [full, short(row), short(header)].into_iter().find(clear).unwrap_or(short(header - gap));
        let popover = place(&picker);
        let (x0, hue_y) = (popover.x + step, popover.y + step);
        let sv_y = hue_y + header + step;
        let (hue, sv) = (r(x0, hue_y, bar, header), r(x0, sv_y, picker.square, picker.square));
        let (cx, column_w) = (x0 + picker.square + step, bar - step - picker.square);
        let swatch_w = (column_w - (picker.columns - 1) * gap) / picker.columns;
        let grid = |y: i32, i: usize| {
            let (column, line) = (i as i32 % picker.columns, i as i32 / picker.columns);
            r(cx + column * (swatch_w + gap), y + line * (picker.swatch_h + gap), swatch_w, picker.swatch_h)
        };
        let mut y = sv_y;
        let (preview, label_w) = if picker.columns == COLUMNS {
            y += row + gap;
            (r(cx, sv_y, column_w, row), column_w)
        } else {
            let half = (column_w - gap) / 2;
            (r(cx + column_w - half, sv_y, half, header - gap), half)
        };
        let presets_label = r(cx, y, label_w, header);
        y += header;
        let presets = core::array::from_fn(|i| grid(y, i));
        y += rows(16 / picker.columns, picker.swatch_h) + step;
        let recent_label = r(cx, y, column_w, header);
        y += header;
        let recent = core::array::from_fn(|i| grid(y, i));
        let popover = r(popover.x, popover.y, popover.w, popover.h);
        let palette = r(x0, hue_y, bar, sv_y + picker.square - hue_y);
        let lines = (TEXTURES.len() as i32 + COLUMNS - 1) / COLUMNS;
        let size = (COLUMNS * (TEXTURE.0 + gap) - gap + 2 * step, lines * (TEXTURE.1 + gap) - gap + 2 * step);
        let panel = beside_well("Texture", texture_anchor, size, client, top + row, theme).rect();
        let textures = core::array::from_fn(|i| {
            let (column, line) = (i as i32 % COLUMNS, i as i32 / COLUMNS);
            r(panel.x + step + column * (TEXTURE.0 + gap), panel.y + step + line * (TEXTURE.1 + gap), TEXTURE.0, TEXTURE.1)
        });
        let texture_popover = r(panel.x, panel.y, panel.w, panel.h);
        let ((font_w, font_h), lines) = (FONT, 12 / FONT_COLUMNS);
        let fonts_w = FONT_COLUMNS * (font_w + gap) - gap;
        let size = (fonts_w + 2 * step, lines * (font_h + gap) + LETTER_H + 3 * step);
        let panel = beside_well("Letters", letters_anchor, size, client, top + row, theme).rect();
        let (x0, y0) = (panel.x + step, panel.y + step);
        let fonts = core::array::from_fn(|i| {
            let (column, line) = (i as i32 % FONT_COLUMNS, i as i32 / FONT_COLUMNS);
            r(x0 + column * (font_w + gap), y0 + line * (font_h + gap), font_w, font_h)
        });
        let count = SIZES.len() as i32;
        let letter_w = (fonts_w - (count - 1) * gap) / count;
        let letters = core::array::from_fn(|i| r(x0 + i as i32 * (letter_w + gap), y0 + lines * (font_h + gap) + step, letter_w, LETTER_H));
        let letters_popover = r(panel.x, panel.y, panel.w, panel.h);
        let canvas_x = side + step;
        // A bar in the margin clears the hairline round the image.
        let line = theme.border_width.max(1);
        let margin = step.max(ScrollBar::DEFAULT_WIDTH + line);
        let mut layout = Self {
            scale, grid: g, client: Rect::new(people, 0, client_w, client_h), people: r(-people, top, people, 4096),
            sidebar: r(0, top, side, 4096),
            tools_header, tools, sizes_header, sizes, slider, size_card, colors_header, well, styles_header, styles,
            textures_header, texture_well, texture_popover, textures,
            letters_well, letters_popover, fonts, letters,
            popover, presets_label, presets, recent_label, recent, palette, hue, sv, preview,
            status: r(canvas_x, top, 4096, row),
            canvas_x: (people + canvas_x) * scale,
            canvas_y: (top + row) * scale,
            margin: margin * scale,
            scroll: ScrollView::new(Rect::new(0, 0, 0, 0)),
            line: line * scale,
        };
        let (w, h) = layout.content_size(width, height);
        layout.scroll = ScrollView::new(Rect::new(people + canvas_x, top + row, w as i32 + margin, h as i32 + margin)).with_gutter(margin);
        layout
    }
    /// A rectangle in device pixels, in logical units.
    pub fn logical(&self, r: Rect) -> Rect { Rect::new(r.x / self.scale, r.y / self.scale, r.w / self.scale, r.h / self.scale) }
    /// A rectangle in logical units, in device pixels.
    pub fn device(&self, r: Rect) -> Rect { Rect::new(r.x * self.scale, r.y * self.scale, r.w * self.scale, r.h * self.scale) }
    /// The popover that a well opens: the color well's at `popover`, the texture well's at
    /// `texture_popover`, and the letters' at `letters_popover`.
    pub fn open_popover(&self, well: Well, theme: &Theme) -> Popover {
        let (name, well, panel) = match well {
            Well::Color => ("Color", self.well, self.popover),
            Well::Texture => ("Texture", self.texture_well, self.texture_popover),
            Well::Letters => ("Letters", self.letters_well, self.letters_popover),
        };
        let size = self.logical(panel);
        beside_well(name, self.logical(well), (size.w, size.h), self.client, self.canvas_y / self.scale, theme)
    }
    pub fn canvas(&self, width: usize, height: usize) -> Rect {
        self.canvas_part(0, 0, width as i32, height as i32)
    }
    /// Where a part of the image lies in the window.
    pub fn canvas_part(&self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        let (x0, y0) = self.scroll.offset();
        Rect::new(self.canvas_x + (x - x0) * self.scale, self.canvas_y + (y - y0) * self.scale, w * self.scale, h * self.scale)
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
    /// finer hues, and each of the 360 hues has a column at scale 1 and 2. A drag past an end
    /// of the bar stays on its last column.
    pub fn hue_at(&self, x: i32) -> u16 {
        super::node::hue_at((x - self.hue.x).clamp(0, self.hue.w - 1) as usize, self.hue.w as usize)
    }
    /// The saturation and the value at a point of the square, or at the nearest one to it.
    pub fn sv_at(&self, x: i32, y: i32) -> (u8, u8) {
        let end = self.sv.w - 1;
        super::node::sv_at((x - self.sv.x).clamp(0, end) as usize, (y - self.sv.y).clamp(0, end) as usize, self.sv.w as usize)
    }
    /// The square a knob takes on `r` with its middle `(x, y)` logical units from its corner, or as
    /// near there as it stays inside.
    fn knob(&self, r: Rect, x: i32, y: i32) -> Rect {
        let d = self.hue.h - 2 * self.scale;
        let at = |from: i32, side: i32, v: i32| from + (v * self.scale - d / 2).clamp(0, (side - d).max(0));
        Rect::new(at(r.x, r.w, x), at(r.y, r.h, y), d, d)
    }
    /// The knob that marks a hue on the bar.
    pub fn hue_knob(&self, hue: u16) -> Rect {
        let bar = self.logical(self.hue);
        self.knob(self.hue, (i32::from(hue) * bar.w + 180) / 360, bar.h / 2)
    }
    /// The knob that marks a shade in the square.
    pub fn shade_knob(&self, sat: u8, val: u8) -> Rect {
        let side = self.logical(self.sv).w;
        let at = |v: u8| (i32::from(v) * side + 127) / 255;
        self.knob(self.sv, at(sat), side - at(val))
    }
    /// The rows the palette's controls take, from the menu bar down, in device pixels: what a
    /// change of tool, size, color, texture, or style repaints.
    pub fn controls(&self) -> Rect {
        let bottom = self.styles[0].bottom() + self.grid.step * self.scale;
        Rect::new(self.sidebar.x, self.sidebar.y, self.sidebar.w, bottom - self.sidebar.y)
    }
}
/// A well's popover, right of the well where that has the room, and below `top`, where the status
/// line ends.
fn beside_well(name: &str, well: Rect, size: (i32, i32), client: Rect, top: i32, theme: &Theme) -> Popover {
    Popover::open(name, well, Side::Right, size, Rect::new(client.x, top, client.w, client.h - top), theme)
}
