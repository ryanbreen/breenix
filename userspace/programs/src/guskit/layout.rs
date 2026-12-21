//! Device rectangles derived from Gus Kit's logical content layout.
use libbui::{layout::content_rect, widget::menu_bar::MENU_BAR_HEIGHT, Rect};

#[derive(Clone, Copy)]
pub struct Layout {
    pub scale: i32,
    pub tools: [Rect; 7],
    pub tool_text: [(i32, i32); 7],
    pub sizes: [Rect; 3],
    pub size_text: [(i32, i32); 3],
    pub palette: Rect,
    pub hue: Rect,
    pub sv: Rect,
    pub recent_label: Rect,
    pub recent_text: (i32, i32),
    pub recent: [Rect; 8],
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
}
impl Layout {
    pub fn new(scale: u32) -> Self {
        // The tools start inside the content inset, below the menu bar, and the canvas below them.
        let origin = content_rect(Rect::new(0, MENU_BAR_HEIGHT, 0, 0), 1);
        let (left, top) = (origin.x, origin.y);
        let scale = scale as i32;
        let r = |x, y, w, h| Rect::new(x * scale, y * scale, w * scale, h * scale);
        let at = |x, y, w, h| r(left + x, top + y, w, h);
        Self {
            scale,
            tools: core::array::from_fn(|i| at(i as i32 * 38, 0, 36, 16)),
            tool_text: core::array::from_fn(|i| ((left + 2 + i as i32 * 38) * scale, (top + 2) * scale)),
            sizes: core::array::from_fn(|i| at(i as i32 * 22, 18, 20, 16)),
            size_text: core::array::from_fn(|i| ((left + 3 + i as i32 * 22) * scale, (top + 19) * scale)),
            palette: at(0, 35, 780, 118), hue: at(0, 35, 780, 18), sv: at(0, 53, 100, 100),
            recent_label: at(108, 53, 144, 14), recent_text: ((left + 108) * scale, (top + 55) * scale),
            recent: core::array::from_fn(|i| at(108 + i as i32 * 18, 67, 16, 16)),
            status: at(110, 127, 670, 26), picker: r(150, 100, 500, 400),
            session: r(220, 200, 360, 180), session_title: r(230, 210, 340, 20),
            address_label: r(230, 230, 340, 20), address: r(270, 250, 300, 24),
            name_label: r(230, 280, 340, 20), name: r(270, 300, 300, 24),
            session_status: r(230, 340, 340, 30),
            confirm: r(180, 220, 440, 64), confirm_label: r(190, 242, 420, 20),
            canvas_x: left * scale,
            canvas_y: (top + 153) * scale,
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
        Rect::new(self.canvas_x, self.canvas_y, (width - 2 * self.canvas_x).max(0), (height - self.canvas_y - self.canvas_x).max(0))
    }
    pub fn content_size(&self, width: u32, height: u32) -> (usize, usize) {
        let (view, scale) = (self.view(width as i32, height as i32), self.scale as u32);
        ((view.w as u32).div_ceil(scale) as usize, (view.h as u32).div_ceil(scale) as usize)
    }
    pub fn point(&self, x: i32, y: i32, width: usize, height: usize) -> Option<(i32, i32)> {
        let r = self.canvas(width, height);
        r.contains(x, y).then_some(((x - r.x) / self.scale, (y - r.y) / self.scale))
    }
    pub fn hue_at(&self, x: i32) -> u16 {
        super::node::hue_at(((x - self.hue.x) / self.scale) as usize, (self.hue.w / self.scale) as usize)
    }
    pub fn sv_at(&self, x: i32, y: i32) -> (u8, u8) {
        super::node::sv_at(((x - self.sv.x) / self.scale) as usize,
            ((y - self.sv.y) / self.scale) as usize, (self.sv.w / self.scale) as usize)
    }
}
