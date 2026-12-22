use alloc::vec::Vec;

use libgfx::surface::Surface as FrameBuf;
use crate::drawing as shapes;

use crate::input::InputState;
use crate::rect::Rect;
use crate::text;
use crate::theme::Theme;

const TITLE_BAR_H: i32 = 24;
const BUTTON_BAR_H: i32 = 32;
const BUTTON_W: i32 = 60;
const BUTTON_H: i32 = 22;
const BUTTON_GAP: i32 = 8;
const ROW_PAD_LEFT: i32 = 4;

/// A file or directory entry for the picker.
pub struct FileEntry {
    pub name: Vec<u8>,
    pub is_dir: bool,
    pub size: u64,
}

/// Result of a FilePicker update cycle.
#[derive(Debug, PartialEq, Eq)]
pub enum FilePickerResult {
    /// The editable path was submitted; the caller reads that directory.
    NavigatePath(Vec<u8>),
    /// Still open, no action taken.
    Active,
    /// User confirmed selection of the entry at this index.
    Selected(usize),
    /// User wants to navigate into the directory at this index.
    NavigateDir(usize),
    /// User cancelled the dialog.
    Cancelled,
}

/// Modal file picker dialog with scrollable file list.
pub struct FilePicker {
    rect: Rect,
    path: Vec<u8>,
    entries: Vec<FileEntry>,
    selected: Option<usize>,
    scroll_offset: usize,
    visible_rows: usize,
    row_height: i32,
    scroll_rail_width: i32,
    list_area: Rect,
    open_btn: Rect,
    cancel_btn: Rect,
    open_hovered: bool,
    open_pressed: bool,
    /// The path field held focus when the confirming button went down, so its release
    /// submits the typed path as Return does (the press itself takes the field's focus).
    open_submits_path: bool,
    cancel_hovered: bool,
    cancel_pressed: bool,
    last_click: Option<(usize, u64, i32, i32)>,
    path_field: super::text_field::TextField,
    error: Option<Vec<u8>>,
    redraw: bool,
    /// The confirming button's label: Open, or Save in a picker that asks for a name to save to.
    action: &'static str,
}

impl FilePicker {
    pub fn new(rect: Rect, path: Vec<u8>, mut entries: Vec<FileEntry>, theme: &Theme) -> Self {
        sort_entries(&mut entries);
        let mut path_field = super::text_field::TextField::new(path_rect(rect), 4096);
        path_field.insert_str(core::str::from_utf8(&path).unwrap_or(""));
        let none = Rect::new(0, 0, 0, 0);
        let mut picker = Self {
            last_click: None,
            path_field,
            error: None,
            redraw: false,
            rect,
            path,
            entries,
            selected: None,
            scroll_offset: 0,
            visible_rows: 0,
            row_height: text::text_height(theme) + 4,
            scroll_rail_width: 0,
            list_area: none,
            open_btn: none,
            cancel_btn: none,
            open_hovered: false,
            open_pressed: false,
            open_submits_path: false,
            cancel_hovered: false,
            cancel_pressed: false,
            action: "Open",
        };
        picker.place(theme);
        picker
    }

    /// Label the confirming button `label` (Open by default), as a Save picker does.
    pub fn with_action(mut self, label: &'static str) -> Self {
        self.action = label;
        self
    }

    /// The confirming button's label.
    pub fn action(&self) -> &'static str {
        self.action
    }

    /// Move the picker to `rect`, keeping its folder, selection, and the path field's text,
    /// caret, and focus.
    pub fn set_rect(&mut self, rect: Rect, theme: &Theme) {
        if rect == self.rect {
            return;
        }
        crate::layout::layout_changed();
        self.rect = rect;
        self.last_click = None;
        self.place(theme);
        let max = self.entries.len().saturating_sub(self.visible_rows);
        self.scroll_offset = self.scroll_offset.min(max);
        self.reveal();
    }

    /// The path field, list, and buttons inside `self.rect`.
    fn place(&mut self, theme: &Theme) {
        let rect = self.rect;
        let (_, body) = rect.split_top(TITLE_BAR_H);
        let (btn_bar, list_body) = body.split_bottom(BUTTON_BAR_H);
        self.list_area = list_body.inset(1);
        self.visible_rows = if self.row_height > 0 { (self.list_area.h / self.row_height).max(0) as usize } else { 0 };
        let total_btn_w = BUTTON_W * 2 + BUTTON_GAP;
        let btn_x = btn_bar.x + btn_bar.w - total_btn_w - 8;
        let btn_y = btn_bar.y + (btn_bar.h - BUTTON_H) / 2;
        self.cancel_btn = Rect::new(btn_x, btn_y, BUTTON_W, BUTTON_H);
        self.open_btn = Rect::new(btn_x + BUTTON_W + BUTTON_GAP, btn_y, BUTTON_W, BUTTON_H);
        self.scroll_rail_width = (text::text_width(b"^ more ^", theme).max(text::text_width(b"v more v", theme)) + 8)
            .min(self.list_area.w.max(0));
        self.path_field.set_rect(path_rect(rect));
    }

    /// Replace the displayed directory and entries, resetting scroll and selection.
    pub fn navigate(&mut self, path: Vec<u8>, mut entries: Vec<FileEntry>) {
        crate::layout::layout_changed();
        sort_entries(&mut entries);
        self.path_field = super::text_field::TextField::new(path_rect(self.rect), 4096);
        self.path_field
            .insert_str(core::str::from_utf8(&path).unwrap_or(""));
        self.error = None;
        self.last_click = None;
        self.path = path;
        self.entries = entries;
        self.selected = None;
        self.scroll_offset = 0;
    }

    /// Get the currently selected entry, if any.
    pub fn selected_entry(&self) -> Option<&FileEntry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    /// Process input and return the result.
    pub fn last_update_redraw(&self) -> bool {
        self.redraw
    }
    fn visual_state(&self) -> (Option<usize>, usize, bool, bool, bool, bool, bool) {
        (
            self.selected,
            self.scroll_offset,
            self.open_hovered,
            self.open_pressed,
            self.cancel_hovered,
            self.cancel_pressed,
            self.path_field.is_focused(),
        )
    }
    pub fn update(&mut self, input: &InputState) -> FilePickerResult {
        let before = self.visual_state();
        let result = self.update_inner(input);
        self.redraw = before != self.visual_state() || self.path_field.last_update_redraw();
        result
    }
    fn update_inner(&mut self, input: &InputState) -> FilePickerResult {
        let field_focused = self.path_field.is_focused();
        self.path_field.update(input);
        self.open_hovered = self.open_btn.contains(input.mouse_x, input.mouse_y);
        self.cancel_hovered = self.cancel_btn.contains(input.mouse_x, input.mouse_y);

        if self.open_hovered && input.mouse_pressed {
            self.open_pressed = true;
            self.open_submits_path = field_focused || self.selected.is_none();
        }
        if self.cancel_hovered && input.mouse_pressed {
            self.cancel_pressed = true;
        }

        if input.mouse_released {
            if self.cancel_pressed && self.cancel_hovered {
                self.cancel_pressed = false;
                return FilePickerResult::Cancelled;
            }
            if self.open_pressed && self.open_hovered {
                self.open_pressed = false;
                // A typed path goes the way Return sends it, so Save reaches the caller's
                // replace check; otherwise the button activates the selected row.
                if self.open_submits_path {
                    return FilePickerResult::NavigatePath(self.path_field.text().as_bytes().to_vec());
                }
                if let Some(idx) = self.selected {
                    return self.activate(idx);
                }
            }
            self.open_pressed = false;
            self.cancel_pressed = false;
        }

        if input.mouse_pressed
            && self.error.is_none()
            && self.list_area.contains(input.mouse_x, input.mouse_y)
        {
            // Controls own the side rail, never an entry row.
            let rail = self.scroll_rail();
            if rail.contains(input.mouse_x, input.mouse_y)
                && self.scroll_offset > 0 && input.mouse_y < rail.y + self.row_height {
                self.scroll(1);
                self.last_click = None;
                return FilePickerResult::Active;
            }
            if rail.contains(input.mouse_x, input.mouse_y)
                && self.scroll_offset + self.visible_rows < self.entries.len()
                && input.mouse_y >= rail.y + rail.h - self.row_height {
                self.scroll(-1);
                self.last_click = None;
                return FilePickerResult::Active;
            }
            if rail.contains(input.mouse_x, input.mouse_y) { return FilePickerResult::Active; }
            let row = ((input.mouse_y - self.list_area.y) / self.row_height) as usize;
            let idx = self.scroll_offset + row;
            if idx < self.entries.len() && row < self.visible_rows {
                self.selected = Some(idx);
                let double = self.last_click.is_some_and(|(old, t, x, y)| {
                    old == idx
                        && input.time_ms >= t
                        && input.time_ms - t <= 400
                        && (i64::from(input.mouse_x) - i64::from(x)).abs() <= 4
                        && (i64::from(input.mouse_y) - i64::from(y)).abs() <= 4
                });
                self.last_click = Some((idx, input.time_ms, input.mouse_x, input.mouse_y));
                if double {
                    self.last_click = None;
                    return self.activate(idx);
                }
            }
        }

        FilePickerResult::Active
    }

    pub fn path_field(&mut self) -> &mut super::text_field::TextField {
        &mut self.path_field
    }
    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }
    pub fn visible_rows(&self) -> usize {
        self.visible_rows
    }
    pub fn error(&self) -> Option<&[u8]> {
        self.error.as_deref()
    }
    pub fn show_error(&mut self, message: &[u8]) {
        crate::layout::layout_changed();
        self.error = Some(message.to_vec());
        self.entries.clear();
        self.selected = None;
        self.scroll_offset = 0;
        self.last_click = None;
    }
    fn scroll_rail(&self) -> Rect {
        let width = if self.entries.len() > self.visible_rows { self.scroll_rail_width } else { 0 };
        Rect::new(self.list_area.x + self.list_area.w - width, self.list_area.y, width, self.list_area.h)
    }
    fn reveal(&mut self) {
        let before = self.scroll_offset;
        if let Some(i) = self.selected {
            self.scroll_offset = self.scroll_offset.min(i);
            if i >= self.scroll_offset + self.visible_rows {
                self.scroll_offset = (i + 1).saturating_sub(self.visible_rows.max(1));
            }
        }
        if self.scroll_offset != before { crate::layout::layout_changed(); }
    }
    /// Wheel direction is positive up, three rows per step.
    pub fn scroll(&mut self, steps: i32) {
        let before = self.scroll_offset;
        let max = self.entries.len().saturating_sub(self.visible_rows);
        self.scroll_offset =
            (self.scroll_offset as i64 - i64::from(steps) * 3).clamp(0, max as i64) as usize;
        if self.scroll_offset != before { crate::layout::layout_changed(); }
    }
    pub fn key(&mut self, input: &crate::KeyInput<'_>) -> FilePickerResult {
        self.redraw = false;
        let before = self.visual_state();
        let result = self.key_inner(input);
        self.redraw |= before != self.visual_state();
        result
    }
    fn key_inner(&mut self, input: &crate::KeyInput<'_>) -> FilePickerResult {
        use crate::Key;
        if input.key == Key::Escape {
            return FilePickerResult::Cancelled;
        }
        if input.key == Key::Tab {
            self.path_field.set_focused(true);
            return FilePickerResult::Active;
        }
        // Enter submits the path only when the field owns focus.
        if self.path_field.is_focused() {
            if input.key == Key::Enter {
                return FilePickerResult::NavigatePath(self.path_field.text().as_bytes().to_vec());
            }
            self.path_field.key(input);
            self.redraw = self.path_field.last_update_redraw();
            return FilePickerResult::Active;
        }
        if self.error.is_some() || self.entries.is_empty() {
            return FilePickerResult::Active;
        }
        let last = self.entries.len() - 1;
        self.selected = match input.key {
            Key::Down => Some(self.selected.map_or(0, |i| (i + 1).min(last))),
            Key::Up => Some(self.selected.map_or(last, |i| i.saturating_sub(1))),
            Key::PageDown => Some(
                self.selected
                    .map_or(0, |i| (i + self.visible_rows.max(1)).min(last)),
            ),
            Key::PageUp => Some(
                self.selected
                    .map_or(last, |i| i.saturating_sub(self.visible_rows.max(1))),
            ),
            Key::Home => Some(0),
            Key::End => Some(last),
            Key::Enter => {
                return self
                    .selected
                    .map_or(FilePickerResult::Active, |i| self.activate(i))
            }
            _ => self.selected,
        };
        self.reveal();
        FilePickerResult::Active
    }

    /// Draw the complete dialog.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        // Background
        shapes::fill_rect(
            fb,
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.panel_bg,
        );

        // Title bar
        let title_rect = Rect::new(self.rect.x, self.rect.y, self.rect.w, TITLE_BAR_H);
        shapes::fill_rect(
            fb,
            title_rect.x,
            title_rect.y,
            title_rect.w,
            title_rect.h,
            theme.widget_bg,
        );
        self.path_field.draw(fb, theme);
        shapes::draw_line(
            fb,
            self.rect.x,
            self.rect.y + TITLE_BAR_H,
            self.rect.x + self.rect.w - 1,
            self.rect.y + TITLE_BAR_H,
            theme.border,
        );

        // List area background
        shapes::fill_rect(
            fb,
            self.list_area.x,
            self.list_area.y,
            self.list_area.w,
            self.list_area.h,
            theme.panel_bg,
        );

        if let Some(message) = &self.error {
            text::draw_text(
                fb,
                message,
                self.list_area.x + 4,
                self.list_area.y + 4,
                theme.text_primary,
                theme,
            );
        }
        // Clip entry ink and selection to the area beside the controls.
        let rail = self.scroll_rail();
        let entry_width = self.list_area.w - rail.w;
        crate::drawing::push_clip(fb, libgfx::surface::Rect::new(self.list_area.x, self.list_area.y, entry_width, self.list_area.h));
        let end = (self.scroll_offset + self.visible_rows).min(self.entries.len());
        for i in self.scroll_offset..end {
            let row = (i - self.scroll_offset) as i32;
            let ry = self.list_area.y + row * self.row_height;
            let row_rect = Rect::new(self.list_area.x, ry, entry_width, self.row_height);

            // Highlight selected row
            if self.selected == Some(i) {
                shapes::fill_rect(
                    fb,
                    row_rect.x,
                    row_rect.y,
                    row_rect.w,
                    row_rect.h,
                    theme.accent,
                );
            }

            let text_y = ry + (self.row_height - text::text_height(theme)) / 2;
            let entry = &self.entries[i];

            if entry.is_dir {
                // "[D] dirname"
                let mut label = Vec::with_capacity(entry.name.len() + 4);
                label.extend_from_slice(b"[D] ");
                label.extend_from_slice(&entry.name);
                text::draw_text(
                    fb,
                    &label,
                    self.list_area.x + ROW_PAD_LEFT,
                    text_y,
                    theme.text_primary,
                    theme,
                );
            } else {
                // Filename on left
                text::draw_text(
                    fb,
                    &entry.name,
                    self.list_area.x + ROW_PAD_LEFT,
                    text_y,
                    theme.text_primary,
                    theme,
                );
                // Size on right
                let mut size_buf = [0u8; 16];
                let size_len = format_file_size(entry.size, &mut size_buf);
                let size_text = &size_buf[..size_len];
                let sw = text::text_width(size_text, theme);
                let sx = self.list_area.x + entry_width - sw - ROW_PAD_LEFT;
                text::draw_text(fb, size_text, sx, text_y, theme.text_secondary, theme);
            }
        }

        fb.pop_clip();
        // Scroll indicators in their dedicated rail.
        crate::drawing::push_clip(fb, libgfx::surface::Rect::new(rail.x, rail.y, rail.w, rail.h));
        if self.scroll_offset > 0 {
            let indicator = b"^ more ^";
            let iw = text::text_width(indicator, theme);
            let ix = rail.x + (rail.w - iw) / 2;
            let iy = self.list_area.y + 1;
            text::draw_text(fb, indicator, ix, iy, theme.text_secondary, theme);
        }
        if self.scroll_offset + self.visible_rows < self.entries.len() {
            let indicator = b"v more v";
            let iw = text::text_width(indicator, theme);
            let ix = rail.x + (rail.w - iw) / 2;
            let iy = self.list_area.y + self.list_area.h - self.row_height + 1;
            text::draw_text(fb, indicator, ix, iy, theme.text_secondary, theme);
        }

        fb.pop_clip();
        // Button bar separator
        let sep_y = self.rect.y + self.rect.h - BUTTON_BAR_H;
        shapes::draw_line(
            fb,
            self.rect.x,
            sep_y,
            self.rect.x + self.rect.w - 1,
            sep_y,
            theme.border,
        );

        // Button bar background
        shapes::fill_rect(
            fb,
            self.rect.x,
            sep_y + 1,
            self.rect.w,
            BUTTON_BAR_H - 1,
            theme.widget_bg,
        );

        // Cancel button
        self.draw_button(
            fb,
            &self.cancel_btn,
            b"Cancel",
            self.cancel_hovered,
            self.cancel_pressed,
            theme,
        );

        // The confirming button: Open, or Save
        self.draw_button(
            fb,
            &self.open_btn,
            self.action.as_bytes(),
            self.open_hovered,
            self.open_pressed,
            theme,
        );

        // Outer border
        shapes::draw_rect(
            fb,
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.border,
        );
    }

    fn draw_button(
        &self,
        fb: &mut FrameBuf,
        rect: &Rect,
        label: &[u8],
        hovered: bool,
        pressed: bool,
        theme: &Theme,
    ) {
        let bg = if pressed {
            theme.widget_bg_active
        } else if hovered {
            theme.widget_bg_hover
        } else {
            theme.widget_bg
        };
        shapes::fill_rect(fb, rect.x, rect.y, rect.w, rect.h, bg);
        shapes::draw_rect(fb, rect.x, rect.y, rect.w, rect.h, theme.border);
        text::draw_text_centered(fb, label, rect, theme.text_primary, theme);
    }

    fn activate(&self, idx: usize) -> FilePickerResult {
        if let Some(entry) = self.entries.get(idx) {
            if entry.is_dir {
                FilePickerResult::NavigateDir(idx)
            } else {
                FilePickerResult::Selected(idx)
            }
        } else {
            FilePickerResult::Active
        }
    }
}

/// Format a file size into a human-readable string.
/// Returns the number of bytes written to `buf`.
fn format_file_size(size: u64, buf: &mut [u8; 16]) -> usize {
    if size < 1024 {
        // "N B"
        let n = write_u64(size, buf);
        buf[n] = b' ';
        buf[n + 1] = b'B';
        n + 2
    } else if size < 1024 * 1024 {
        // "N.D KB"
        let whole = size / 1024;
        let frac = (size % 1024) * 10 / 1024;
        let n = write_u64(whole, buf);
        buf[n] = b'.';
        buf[n + 1] = b'0' + frac as u8;
        buf[n + 2] = b' ';
        buf[n + 3] = b'K';
        buf[n + 4] = b'B';
        n + 5
    } else {
        // "N.D MB"
        let whole = size / (1024 * 1024);
        let frac = (size % (1024 * 1024)) * 10 / (1024 * 1024);
        let n = write_u64(whole, buf);
        buf[n] = b'.';
        buf[n + 1] = b'0' + frac as u8;
        buf[n + 2] = b' ';
        buf[n + 3] = b'M';
        buf[n + 4] = b'B';
        n + 5
    }
}

/// Write a u64 as decimal digits into `buf`. Returns number of bytes written.
fn write_u64(val: u64, buf: &mut [u8; 16]) -> usize {
    if val == 0 {
        buf[0] = b'0';
        return 1;
    }
    let mut digits = [0u8; 20];
    let mut n = val;
    let mut count = 0;
    while n > 0 {
        digits[count] = b'0' + (n % 10) as u8;
        n /= 10;
        count += 1;
    }
    for i in 0..count {
        buf[i] = digits[count - 1 - i];
    }
    count
}

/// The path field across the top of a picker at `rect`.
fn path_rect(rect: Rect) -> Rect {
    Rect::new(rect.x + 4, rect.y + 2, (rect.w - 8).max(0), 20)
}

fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
}

impl super::Widget for FilePicker {
    type Event = FilePickerResult;
    fn rect(&self) -> Rect { self.rect }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) { FilePicker::draw(self, fb, theme); }
    fn update(&mut self, input: &InputState) -> Self::Event { FilePicker::update(self, input) }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        use crate::tree::Role;
        let mut n = super::node(key, parent, Role::Dialog, &alloc::format!("{} file", self.action), self.rect, clip);
        n.value = super::name(&self.path).into();
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<crate::tree::Node> {
        use crate::tree::{Role, Flag};
        let mut nodes = alloc::vec![self.tree_node(key, parent, clip)];
        let clip = self.rect.intersection(clip);
        nodes.push(self.path_field.tree_node(&alloc::format!("{key}/path"), Some(key), clip));
        for (suffix, label, rect, pressed) in [
            ("open", self.action, self.open_btn, self.open_pressed),
            ("cancel", "Cancel", self.cancel_btn, self.cancel_pressed),
        ] {
            let mut n = super::node(&alloc::format!("{key}/{suffix}"), Some(key), Role::Button, label, rect, clip);
            super::flag(&mut n, Flag::Pressed, pressed);
            nodes.push(n);
        }
        let list_key = alloc::format!("{key}/list");
        let list = super::node(&list_key, Some(key), Role::List, "Files", self.list_area, clip);
        nodes.push(list);
        // Row geometry matches draw(): the scroll rail and partial bottom row are excluded.
        let rail = self.scroll_rail();
        let rows = Rect::new(self.list_area.x, self.list_area.y, self.list_area.w - rail.w,
            self.visible_rows as i32 * self.row_height).intersection(clip);
        for (i, entry) in self.entries.iter().enumerate() {
            let y = self.list_area.y + (i as i32 - self.scroll_offset as i32) * self.row_height;
            let bounds = Rect::new(self.list_area.x, y, self.list_area.w - rail.w, self.row_height);
            let mut n = super::node(&alloc::format!("{list_key}/{i}"), Some(&list_key), Role::Listitem,
                &super::name(&entry.name), bounds, rows);
            super::flag(&mut n, Flag::Selected, self.selected == Some(i));
            nodes.push(n);
        }
        nodes
    }

}
