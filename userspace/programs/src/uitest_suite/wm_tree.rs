//! Read bwm's live tree against what two apps of known size and order must give.
use breenix_suite::suite::{check, CaseResult};
use breengel::{tree::{Flag, Role, Tree}, tree_page::Page};
use libbreenix::{memory, window::{self, abi::{self, op}}};
use libuitest::{desktop::{desktop_point, expect_desktop}, desktop_snapshot, Session};
use serde_json::json;
use std::time::{Duration, Instant};

struct Reader(abi::MapTree);
impl Reader {
    fn attach() -> Result<Self, String> {
        let mut map = abi::MapTree::default();
        window::call(op::MAP_TREE, &mut map).map_err(|e| e.to_string())?;
        Ok(Self(map))
    }
    fn snapshot(&self) -> Result<Option<Tree>, String> {
        // MAP_TREE id 0 supplies an aligned, read-only mapping held by this reader.
        unsafe { Page::from_mapping(self.0.addr as *mut u8, self.0.len as usize)? }.snapshot()
    }
}
impl Drop for Reader {
    fn drop(&mut self) { let _ = memory::munmap(self.0.addr as *mut u8, self.0.len as usize); }
}
fn status() -> Result<abi::CompositorStatus, String> {
    let mut status = abi::CompositorStatus::default();
    window::call(op::COMPOSITOR_STATUS, &mut status).map_err(|e| e.to_string())?;
    Ok(status)
}
/// Two windows of one client size, in unscaled pixels, the second cascaded 50 logical
/// pixels down and right of the first. Where bwm's chrome puts their frames is bwm's to say.
fn expect(tree: &Tree, ids: [u64; 2], owners: [u64; 2], scale: i64, screen: [i64; 2], minimized: bool) -> Result<(), String> {
    let shown = desktop_snapshot(tree)?;
    let top = usize::from(!minimized);
    // The live windows, in order, each with the flags and value its state gives.
    let nodes: Vec<_> = libuitest::desktop::windows(tree).collect();
    if nodes.len() != 2 { return Err(format!("tree-mismatch desktop has {} windows", nodes.len())); }
    for (index, (id, node)) in nodes.into_iter().enumerate() {
        let hidden = minimized && index == 1;
        let mut flags = vec![Flag::Enabled];
        if !hidden { flags.push(Flag::Visible); }
        if index == top { flags.push(Flag::Focused); }
        let mut value = node.value.clone();
        value.as_object_mut().into_iter().for_each(|fields| { fields.remove("paint"); fields.remove("input"); });
        // Both frames lie on the screen: a shown window is clipped by nothing.
        let clip = if hidden { [node.bounds[0], node.bounds[1], 0, 0] } else { node.bounds };
        if id != ids[index] || node.role != Role::Window || node.flags != flags || node.clip != clip
            || value != json!({"id":ids[index],"owner":owners[index],"z":index,"minimized":hidden,"chromeless":false}) {
            return Err(format!("tree-mismatch desktop window {index} id/flags/clip/value: {node:?}"));
        }
    }
    let state = |index: usize| json!({"focused":index == top, "minimized":minimized && index == 1});
    let mut windows = [state(0), state(1)];
    let mut buttons = windows.clone();
    for (index, title) in ["wm tree lower", "wm tree upper"].into_iter().enumerate() {
        windows[index]["title"] = json!(title);
        windows[index]["owner"] = json!(owners[index]);
        buttons[index]["label"] = json!(title);
    }
    expect_desktop(&json!({"windows":windows, "buttons":buttons}), &shown)?;
    let content = |index: usize| -> [i64; 4] {
        std::array::from_fn(|i| shown["windows"][index]["content"][i].as_i64().unwrap_or(i64::MIN))
    };
    let ([x, y, w, h], upper) = (content(0), content(1));
    if tree.root.bounds != [0, 0, screen[0], screen[1]] || [w, h] != [320, 200]
        || upper != [x + 50 * scale, y + 50 * scale, w, h] {
        return Err(format!("tree-mismatch desktop screen={:?} content={:?} and {upper:?}", tree.root.bounds, [x, y, w, h]));
    }
    Ok(())
}
fn wait(reader: &Reader, ids: [u64; 2], owners: [u64; 2], scale: i64, screen: [i64; 2], minimized: bool) -> Result<Tree, String> {
    let end = Instant::now() + Duration::from_secs(2);
    let mut last = "unpublished compositor tree".to_string();
    loop {
        let before = status()?;
        if let Some(tree) = reader.snapshot()? {
            let after = status()?;
            if before.claim_epoch == after.claim_epoch && before.scene_version == after.scene_version
                && tree.root.value["scene_version"] == json!(after.scene_version) {
                match expect(&tree, ids, owners, scale, screen, minimized) {
                    Ok(()) => return Ok(tree),
                    Err(error) => last = error,
                }
            }
        }
        if Instant::now() >= end { return Err(last); }
        libbreenix::time::sleep_ms(1).map_err(|e| e.to_string())?;
    }
}
pub fn wm_tree() -> CaseResult {
    let mut session = Session::desktop()?;
    let result = (|| -> Result<(), String> {
        let lower = session.launch_app(&[b"/usr/libexec/breenix/uitest-app_test", b"wm tree lower"], 0)?;
        let lower_id = session.wait_window("wm tree lower")?.id;
        let upper = session.launch_app(&[b"/usr/libexec/breenix/uitest-app_test", b"wm tree upper"], 0)?;
        let upper_id = session.wait_window("wm tree upper")?.id;
        let mode = libbreenix::gpu::current_mode().map_err(|e| e.to_string())?;
        let scale = i64::from(mode.scale);
        check(matches!(scale, 1 | 2), "unsupported literal desktop scale").map_err(|e| format!("{e:?}"))?;
        let screen = [i64::from(mode.width),i64::from(mode.height)];
        let reader = Reader::attach()?;
        // A page of a client's size, so a desktop of many windows is not cut short.
        let page = u64::from(abi::limits::DEFAULT_TREE_KIB) * 1024;
        if reader.0.len != page { return Err(format!("the desktop's tree page is {} bytes, not {page}", reader.0.len)); }
        // Attaching is passive: a real pointer event wakes bwm after attachment.
        session.raw_motion(i32::MIN/2, i32::MIN/2)?;
        let tree = wait(&reader, [lower_id, upper_id], [lower, upper], scale, screen, false)?;
        // The pointer is at the origin: move to the upper window's minimize button.
        let (x, y) = desktop_point(&tree, &format!("minimize-{upper_id}"))?;
        session.raw_motion(x, y)?;
        session.raw_press(0x110)?;
        session.raw_release(0x110)?;
        wait(&reader, [lower_id, upper_id], [lower, upper], scale, screen, true).map(|_| ())
    })();
    let teardown = session.teardown();
    result?;
    teardown?;
    Ok(())
}
