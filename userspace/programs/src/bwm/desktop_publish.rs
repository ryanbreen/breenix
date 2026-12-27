//! Reader-gated publication for the current compositor claim.
use libbreenix::{error::Error, window::{self, abi::{self, cursor_shape, op}}};
use breengel::tree::{Flag, Node, Role};
use super::{desk::Control, desktop_tree::{Bounds, Chrome, WindowState}};

/// Mappings belong to this compositor claim; external mappings count as readers.
pub(super) struct Publisher {
    page: abi::MapTree,
    readers: abi::MapTree,
    serializations: u64,
}
impl Publisher {
    pub(super) fn new() -> Result<Self, Error> {
        let mut page = abi::MapTree::default();
        window::call(op::MAP_TREE, &mut page)?;
        let readers = match window::map_tree_readers(0) {
            Ok(readers) => readers,
            Err(error) => {
                let _ = libbreenix::memory::munmap(page.addr as *mut u8, page.len as usize);
                return Err(error);
            }
        };
        Ok(Self { page, readers, serializations: 0 })
    }
    /// `pointer` is the one on the screen, `font` measures the bars' labels as it drew them, and
    /// `label` is a drag's, with where it lies.
    pub(super) fn publish(&mut self, windows: &[super::desk::Window], stack: &super::stack::Stack,
        screen: [i64; 2], clock: &[u8], pointer: Option<super::compositor::Pointer>,
        font: &mut Option<libgfx::ttf_font::CachedFont>, label: Option<((String, u32, bool), [i32; 4])>) -> Result<(), String> {
        // Only this mapped atomic load is added to an unattached main-loop turn.
        let readers = unsafe { &*(self.readers.addr as *const abi::TreeReaderState) }
            .readers.load(core::sync::atomic::Ordering::Acquire);
        if readers == 0 { return Ok(()); }
        {
            let mut before = abi::CompositorStatus::default();
            window::call(op::COMPOSITOR_STATUS, &mut before).map_err(|e| e.to_string())?;
            // A registration may have arrived after this turn's discovery. Do not
            // stamp its scene version onto an incomplete local stack.
            let mut listed = Vec::new();
            super::session::list_windows(&mut listed).map_err(|e| e.to_string())?;
            if listed.len() != windows.len() || listed.iter().any(|info| {
                !windows.iter().any(|win| win.window_id == info.id
                    && win.owner_pid == info.owner_pid
                    && win.content_width() == info.width as usize
                    && win.content_height() == info.height as usize)
            }) { return Ok(()); }
            let pointer = pointer.map(|p| (shape_name(p.shape),
                bounds(super::compositor::pointer_footprint(p, super::config::ui().scale as i32))));
            let mut tree = super::desktop_tree::build(stack, windows.iter().map(state),
                &super::chrome::desktop_bars(windows, clock, font), pointer, screen, before.scene_version);
            // The look bwm draws with, so a reference picture can say which look it shows.
            tree.root.value["look"] = libjson::json!(super::config::look().name);
            if let Some(((words, count, copying), rect)) = label {
                let bounds = bounds(rect);
                tree.children.push(Node { key: "drag-label".into(), parent: Some("desktop".into()), role: Role::Status, name: words,
                    value: libjson::json!({"count": count, "copy": copying}), bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible] });
            }
            let mut after = abi::CompositorStatus::default();
            window::call(op::COMPOSITOR_STATUS, &mut after).map_err(|e| e.to_string())?;
            if before.claim_epoch != after.claim_epoch || before.scene_version != after.scene_version { return Ok(()); }
            let page = unsafe { breengel::tree_page::Page::from_mapping(self.page.addr as *mut u8, self.page.len as usize)? };
            // MAP_TREE id 0 is writable only by the claimant, on this thread.
            breengel::tree::serialize_for_commit(readers, &mut self.serializations, || unsafe { page.publish(&tree) })
        }
    }
}

/// The tree's rectangle for `(x0, y0, x1, y1)`.
pub(super) fn bounds([x0, y0, x1, y1]: [i32; 4]) -> Bounds {
    [x0, y0, x1.saturating_sub(x0).max(0), y1.saturating_sub(y0).max(0)].map(i64::from)
}

/// What the tree says of a window, from the geometry that draws it and takes its clicks.
fn state(win: &super::desk::Window) -> WindowState<'_> {
    let control = |control| {
        let (x, y, w, h) = win.control_rect(control);
        bounds([x, y, x + w as i32, y + h as i32])
    };
    let (x0, y0, x1, y1) = win.bounds();
    WindowState {
        id: win.window_id,
        title: core::str::from_utf8(&win.title[..win.title_len]).unwrap_or("�"),
        owner: win.owner_pid,
        bounds: bounds(win.frame()),
        paint: bounds([x0, y0, x1, y1]),
        input: bounds(win.input()),
        content: bounds(win.content_rect()),
        corners: i64::from(win.corners()),
        chrome: (!win.chromeless).then(|| Chrome {
            title: bounds(win.title_rect()),
            close: control(Control::Close),
            maximize: (!win.fixed).then(|| (control(Control::Maximize), win.back.is_some())),
            minimize: control(Control::Minimize),
        }),
    }
}

fn shape_name(shape: u32) -> &'static str {
    match shape {
        cursor_shape::RESIZE_NS => "resize-ns",
        cursor_shape::RESIZE_EW => "resize-ew",
        cursor_shape::RESIZE_NWSE => "resize-nwse",
        cursor_shape::RESIZE_NESW => "resize-nesw",
        cursor_shape::TEXT => "text",
        cursor_shape::HAND => "hand",
        cursor_shape::HIDDEN => "hidden",
        _ => "arrow",
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        for map in [self.page, self.readers] {
            let _ = libbreenix::memory::munmap(map.addr as *mut u8, map.len as usize);
        }
    }
}
