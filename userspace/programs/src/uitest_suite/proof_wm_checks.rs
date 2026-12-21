//! WM scenario expectations: the desktop's structure as bwm reports it, checked against the
//! scene's own size and the cascade, and the scene's pixels inside the contents it reports. No
//! size or colour of the window manager's chrome is written here (ruling DEV-541(4)).
use libbui::tree::{Flag, Role, Tree};
use libpixcheck::{Frame, Options, Predicate, Rect};
use serde_json::json;

/// Match a captured front with the generation pinned by a completed composite.
pub fn front_matches(captured: u64, before: u64, after: u64, projected_commit: u64, projected_generation: u64) -> bool {
    // Pixel publication advances the generation (kernel/src/window/ops.rs).
    // With the front
    // stable across CAPTURE, a newer commit at the same generation can only
    // acknowledge metadata (U23a); it cannot hide a newer pixel frame.
    before == after && after == projected_generation && captured <= projected_commit
}

/// The two scenario windows hold the widget scene at its own size, in logical pixels, and bwm
/// cascades the second this far down and right of the first. These are the scene's and the
/// placement policy's; where the chrome puts each frame around its content is bwm's to report.
const CONTENT: [i64; 2] = [640, 400];
const CASCADE: i64 = 50;

fn node<'a>(tree: &'a Tree, key: &str) -> Result<&'a libbui::tree::Node, String> {
    tree.children.iter().find(|n| n.key == key)
        .ok_or_else(|| format!("tree-mismatch node={key} field=key missing"))
}

/// Whether `inner` lies in `outer`; both are `[x, y, w, h]`.
fn inside(inner: [i64; 4], outer: [i64; 4]) -> bool {
    inner[2] > 0 && inner[3] > 0 && inner[0] >= outer[0] && inner[1] >= outer[1]
        && inner[0] + inner[2] <= outer[0] + outer[2] && inner[1] + inner[3] <= outer[1] + outer[3]
}

fn overlaps(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

pub fn desktop(
    tree: &Tree,
    ids: [u64; 2],
    owners: [u64; 2],
    scale: u32,
    screen: [u32; 2],
    top: usize,
) -> Result<(), String> {
    if !matches!(scale, 1 | 2) || top > 1 {
        return Err("WM oracle scale or top outside contract".into());
    }
    let s = i64::from(scale);
    let mismatch = |field| format!("tree-mismatch node=desktop field={field} reported={tree:?}");
    let bounds = [0, 0, i64::from(screen[0]), i64::from(screen[1])];
    if tree.root.key != "desktop"
        || tree.root.role != Role::Canvas
        || tree.root.bounds != bounds
        || tree.root.clip != bounds
        || tree.root.flags != [Flag::Enabled, Flag::Visible]
        || tree.children.iter().filter(|n| n.role == Role::Window).count() != 2
    {
        return Err(mismatch("root/bounds/window-count"));
    }
    let mut contents = [[0; 4]; 2];
    for (z, index) in [1 - top, top].into_iter().enumerate() {
        let n = &tree.children[z];
        let mut flags = vec![Flag::Enabled, Flag::Visible];
        if index == top {
            flags.push(Flag::Focused);
        }
        if n.key != format!("window-{}", ids[index])
            || n.parent.as_deref() != Some("desktop")
            || n.role != Role::Window
            || n.name != ["wm scenario lower", "wm scenario upper"][index]
            || n.clip != n.bounds
            || !inside(n.bounds, bounds)
            || n.flags != flags
            || n.value
                != json!({"id":ids[index],"owner":owners[index],"z":z,
                "minimized":false,"chromeless":false,"paint":n.value["paint"],"input":n.value["input"]})
        {
            return Err(mismatch("title/bounds/z/focus/owner"));
        }
        // The content holds the scene at its size, inside the frame, below the title bar.
        let content = node(tree, &format!("content-{}", ids[index]))?;
        let title = node(tree, &format!("title-{}", ids[index]))?;
        if content.bounds[2..] != [CONTENT[0] * s, CONTENT[1] * s] || !inside(content.bounds, n.bounds)
            || !inside(title.bounds, n.bounds) || title.bounds[1] + title.bounds[3] > content.bounds[1] {
            return Err(format!("tree-mismatch node=content-{} field=bounds reported={:?} frame={:?} title={:?}",
                ids[index], content.bounds, n.bounds, title.bounds));
        }
        contents[index] = content.bounds;
    }
    let [lower, upper] = contents;
    if [upper[0] - lower[0], upper[1] - lower[1]] != [CASCADE * s; 2] {
        return Err(format!("tree-mismatch node=content field=cascade lower={lower:?} upper={upper:?}"));
    }
    Ok(())
}

pub fn entry(tree: &Tree, expected: &str, scale: u32) -> Result<(), String> {
    let mut nodes = tree.children.iter().filter(|n| n.key == "entry");
    let node = nodes
        .next()
        .ok_or("tree-mismatch node=entry field=key missing")?;
    let bounds = [20, 42, 240, 28].map(|v| i64::from(v) * i64::from(scale));
    if nodes.next().is_some()
        || node.role != Role::Textfield
        || node.value != json!(expected)
        || node.bounds != bounds
        || node.clip != bounds
        || !node.flags.contains(&Flag::Focused)
        || !node.flags.contains(&Flag::Enabled)
    {
        return Err(format!("tree-mismatch node=entry field=value/bounds/focus expected={expected:?} reported={node:?}"));
    }
    Ok(())
}

/// What covers a window's content on the screen, as bwm reports it: the paint (frame and shadow)
/// of the windows above it, the app bar, the pointer, and the squares its frame's corners cut.
fn covers(tree: &Tree, id: u64) -> Result<Vec<[i64; 4]>, String> {
    let own = node(tree, &format!("window-{id}"))?;
    let z = own.value["z"].as_u64().ok_or("tree-mismatch desktop window z missing")?;
    let mut hidden = vec![node(tree, "appbar")?.bounds];
    for other in tree.children.iter().filter(|n| n.role == Role::Window && n.flags.contains(&Flag::Visible)
        && n.value["z"].as_u64().is_some_and(|other| other > z)) {
        let paint: Vec<i64> = other.value["paint"].as_array().ok_or("tree-mismatch desktop window paint missing")?
            .iter().filter_map(serde_json::Value::as_i64).collect();
        hidden.push(paint.try_into().map_err(|_| "tree-mismatch desktop window paint is not a rectangle")?);
    }
    hidden.extend(tree.children.iter().filter(|n| n.key == "pointer").map(|n| n.bounds));
    let side = node(tree, &format!("content-{id}"))?.value["corners"].as_i64()
        .ok_or("tree-mismatch desktop content corners missing")?;
    let [x, y, w, h] = own.bounds;
    if side > 0 {
        for cx in [x, x + w - side] {
            for cy in [y, y + h - side] { hidden.push([cx, cy, side, side]); }
        }
    }
    Ok(hidden)
}

/// Uniform patches of the scene, in its logical pixels: one exposed in each window, and one
/// where the two overlap, which shows the lower window's panel or the upper window's resting
/// Submit fill by which is on top. They sit clear of the other window's frame and shadow for
/// any chrome that keeps a shadow within the cascade; `screen` refuses a patch the desktop tree
/// reports covered rather than misjudging it.
pub fn screen(frame: Frame<'_>, tree: &Tree, ids: [u64; 2], scale: u32, top: usize) -> Result<(), String> {
    if !matches!(scale, 1 | 2) || top > 1 {
        return Err("WM screen oracle scale/top".into());
    }
    let s = i64::from(scale);
    // The widget scene draws with the fixture theme, so these are its colours.
    let theme = libbui::Theme::fixture();
    let rgb = |c: libgfx::color::Color| [c.r, c.g, c.b];
    let (panel, submit) = (rgb(theme.panel_bg), rgb(theme.widget_bg));
    // The overlap patch, at (332, 94) in the lower scene, is (282, 44) in the upper's Submit.
    for (name, owner, [x, y, w, h], color) in [
        ("lower-exposed", 0, [8, 80, 8, 8], panel),
        ("upper-exposed", 1, [628, 300, 8, 8], panel),
        ("overlap-owner", top, [332 - CASCADE * top as i64, 94 - CASCADE * top as i64, 16, 4],
            if top == 1 { submit } else { panel }),
    ] {
        let content = node(tree, &format!("content-{}", ids[owner]))?.bounds;
        let patch = [content[0] + x * s, content[1] + y * s, w * s, h * s];
        if !inside(patch, content) {
            return Err(format!("WM structural check={name}: patch {patch:?} outside content {content:?}"));
        }
        if let Some(cover) = covers(tree, ids[owner])?.into_iter().find(|cover| overlaps(patch, *cover)) {
            return Err(format!("WM structural check={name}: patch {patch:?} is covered by {cover:?}"));
        }
        let regions = [Rect {
            x: patch[0] as usize,
            y: patch[1] as usize,
            w: patch[2] as usize,
            h: patch[3] as usize,
        }];
        let matched = libpixcheck::structural(
            frame,
            Options {
                regions: &regions,
                ..Default::default()
            },
            Predicate::Uniform {
                region: 0,
                colour: color,
            },
            None,
        )
        .map_err(|e| format!("WM structural check={name}: {e:?}"))?;
        if !matched {
            return Err(format!(
                "pixel-mismatch check={name} expected=#{:02x}{:02x}{:02x} top={top}",
                color[0], color[1], color[2]
            ));
        }
    }
    Ok(())
}
