//! Whole desktops compared by structure (rulings DEV-541 and DEV-543).
//!
//! bwm's desktop tree reports where its windows, their parts, and its bars are. A case compares
//! that structure, clicks the parts it names, and judges pixels inside a client's own content. It therefore holds no size or colour of the window manager's chrome.
use crate::input::{click_target, exposed_region};
use crate::tree::{find, Node, Query, Role, Tree};
use libbui::tree::Flag;
use libpixcheck::Frame;
use serde_json::{json, Value};

fn node<'a>(tree: &'a Tree, key: &str) -> Result<&'a Node, String> {
    find(tree, &Query { key: Some(key), ..Query::default() })
}

fn visible(node: &Node) -> bool { node.flags.contains(&Flag::Visible) }

/// The windows from the bottom up, each with its id.
pub fn windows(tree: &Tree) -> impl DoubleEndedIterator<Item = (u64, &Node)> {
    tree.children.iter().filter(|node| node.role == Role::Window)
        .filter_map(|node| Some((node.value["id"].as_u64()?, node)))
}

/// `inner` lies in `outer`. `part` and `whole` name them in a failure.
fn within(part: &str, inner: [i64; 4], whole: &str, outer: [i64; 4]) -> Result<(), String> {
    if inner[2] >= 0 && inner[3] >= 0 && inner[0] >= outer[0] && inner[1] >= outer[1]
        && inner[0] + inner[2] <= outer[0] + outer[2] && inner[1] + inner[3] <= outer[1] + outer[3] {
        return Ok(());
    }
    Err(format!("tree-mismatch: desktop {part} {inner:?} outside {whole} {outer:?}"))
}

/// The part of `bounds` on the screen `whole`, as bwm clips a node.
fn on_screen([x, y, w, h]: [i64; 4], whole: [i64; 4]) -> [i64; 4] {
    let (left, top) = (x.max(whole[0]), y.max(whole[1]));
    [left, top, ((x + w).min(whole[0] + whole[2]) - left).max(0), ((y + h).min(whole[1] + whole[3]) - top).max(0)]
}

/// A window's state agrees with itself and with its place in the stack: its key names its id,
/// its z is its place from the bottom, and a minimized window is hidden, unfocused, and has no
/// part shown, while a shown one is clipped only by the screen.
fn state(tree: &Tree, id: u64, z: usize, window: &Node) -> Result<(), String> {
    let key = &window.key;
    let lie = |field: &str| Err(format!("tree-mismatch: desktop {key} {field} value={} clip={:?} flags={:?}",
        window.value, window.clip, window.flags));
    if *key != format!("window-{id}") || window.parent.as_deref() != Some("desktop") { return lie("key/parent"); }
    if window.value["z"].as_u64() != Some(z as u64) { return lie("z"); }
    let Some(minimized) = window.value["minimized"].as_bool() else { return lie("minimized") };
    if minimized {
        let parts = tree.children.iter().filter(|node| node.parent.as_deref() == Some(key.as_str()));
        if visible(window) || window.flags.contains(&Flag::Focused) || window.clip[2] != 0 || window.clip[3] != 0
            || parts.clone().any(visible) {
            return lie("minimized but shown");
        }
    } else if window.clip != on_screen(window.bounds, tree.root.bounds)
        || visible(window) != (window.clip[2] > 0 && window.clip[3] > 0) {
        return lie("clip/visible");
    }
    Ok(())
}

/// The desktop's structure as canonical JSON:
///
/// - `windows`, from the bottom up: `title`, `owner`, `focused`, `minimized`, and the
///   rectangles `frame`, `content`, `title_bar`, `close`, `maximize`, and `minimize`. The last four
///   are null for a window without chrome, and `maximize` for one that keeps its size.
/// - `clock`: its text, empty when it is hidden.
/// - `buttons`, the app bar's from the left: `label`, `focused`, and `minimized`.
/// - `pointer`: its shape, or null when bwm draws it on no frame.
///
/// A tree with a part missing, cut short, or outside the part that holds it is refused, and so
/// is one whose windows' z, focus, minimized state, or clip contradict each other.
pub fn desktop_snapshot(tree: &Tree) -> Result<Value, String> {
    if tree.root.key != "desktop" || tree.root.flags.contains(&Flag::Truncated) {
        return Err(format!("tree-mismatch: desktop tree is {:?} {:?}", tree.root.key, tree.root.flags));
    }
    let mut rows = Vec::new();
    let mut focused = 0;
    for (z, (id, window)) in windows(tree).enumerate() {
        let frame = window.bounds;
        state(tree, id, z, window)?;
        focused += usize::from(window.flags.contains(&Flag::Focused));
        let part = |name: &str| -> Result<[i64; 4], String> {
            let key = format!("{name}-{id}");
            let part = node(tree, &key)?;
            if part.parent.as_deref() != Some(window.key.as_str()) {
                return Err(format!("tree-mismatch: desktop {key} has parent {:?}", part.parent));
            }
            within(&key, part.bounds, &window.key, frame)?;
            Ok(part.bounds)
        };
        let content = part("content")?;
        let mut chrome = [Value::Null, Value::Null, Value::Null, Value::Null];
        if window.value["chromeless"] != json!(true) {
            for (slot, name) in chrome.iter_mut().zip(["title", "close", "maximize", "minimize"]) {
                if name == "maximize" && !tree.children.iter().any(|node| node.key == format!("maximize-{id}")) { continue; }
                let bounds = part(name)?;
                if bounds[1] + bounds[3] > content[1] {
                    return Err(format!("tree-mismatch: desktop {name}-{id} {bounds:?} reaches into content {content:?}"));
                }
                *slot = json!(bounds);
            }
        }
        let [title_bar, close, maximize, minimize] = chrome;
        rows.push(json!({"title":window.name, "owner":window.value["owner"],
            "focused":window.flags.contains(&Flag::Focused), "minimized":window.value["minimized"],
            "frame":frame, "content":content, "title_bar":title_bar, "close":close, "maximize":maximize, "minimize":minimize}));
    }
    if focused > 1 { return Err(format!("tree-mismatch: desktop has {focused} focused windows")); }
    let (taskbar, clock, appbar) = (node(tree, "taskbar")?, node(tree, "clock")?, node(tree, "appbar")?);
    within("taskbar", taskbar.bounds, "screen", tree.root.bounds)?;
    within("appbar", appbar.bounds, "screen", tree.root.bounds)?;
    // A hidden clock has no place.
    if clock.value != json!("") { within("clock", clock.bounds, "taskbar", taskbar.bounds)?; }
    let mut buttons = Vec::new();
    for button in tree.children.iter().filter(|node| node.parent.as_deref() == Some("appbar")) {
        within(&button.key, button.bounds, "appbar", appbar.bounds)?;
        buttons.push(json!({"label":button.name, "focused":button.flags.contains(&Flag::Focused),
            "minimized":button.value["minimized"]}));
    }
    let pointer = tree.children.iter().find(|node| node.key == "pointer").map_or(Value::Null, |node| node.value.clone());
    Ok(json!({"windows":rows, "clock":clock.value, "buttons":buttons, "pointer":pointer}))
}

/// Check a snapshot against what the case expects, naming the first field that differs. An
/// object's fields that the expectation leaves out are not compared; a list is, in full.
pub fn expect_desktop(expected: &Value, actual: &Value) -> Result<(), String> {
    fn differs(path: &str, expected: &Value, actual: &Value) -> Option<String> {
        match (expected, actual) {
            (Value::Object(fields), Value::Object(reported)) => fields.iter().find_map(|(name, value)| {
                let path = format!("{path}.{name}");
                match reported.get(name) {
                    Some(other) => differs(&path, value, other),
                    None => Some(format!("{path} is not a field")),
                }
            }),
            (Value::Array(items), Value::Array(reported)) if items.len() == reported.len() => items.iter().zip(reported)
                .enumerate().find_map(|(i, (value, other))| differs(&format!("{path}[{i}]"), value, other)),
            _ if expected == actual => None,
            _ => Some(format!("{path} expected={expected} reported={actual}")),
        }
    }
    differs("desktop", expected, actual).map_or(Ok(()), |detail| Err(format!("tree-mismatch: {detail}")))
}

/// A rectangle a window's value names, such as its `paint` or `input`.
fn window_rect(window: &Node, field: &str) -> Result<[i64; 4], String> {
    let rect: Vec<i64> = window.value[field].as_array().ok_or(format!("desktop window {field} missing"))?
        .iter().filter_map(Value::as_i64).collect();
    rect.try_into().map_err(|_| format!("desktop window {field} is not a rectangle"))
}

/// What hides a desktop node: what takes the clicks of the windows over it (each frame and its
/// resize margin), and the app bar, which bwm draws over windows. A frame's shadow past the
/// margin takes no click.
fn covers(tree: &Tree, key: &str) -> Result<Vec<[i64; 4]>, String> {
    let target = node(tree, key)?;
    let window = if target.role == Role::Window { Some(key) }
        else { target.parent.as_deref().filter(|parent| parent.starts_with("window-")) };
    let in_appbar = key == "appbar" || target.parent.as_deref() == Some("appbar");
    if in_appbar { return Ok(Vec::new()); }
    let z = match window {
        Some(window) => Some(node(tree, window)?.value["z"].as_u64().ok_or("desktop window z missing")?),
        None => None,
    };
    let above = |node: &Node| node.value["z"].as_u64().is_some_and(|other| z.is_none_or(|z| other > z));
    // A part inside this one takes its own presses: a window's controls lie inside its title bar.
    let [x, y, w, h] = target.bounds;
    let siblings = tree.children.iter().filter(move |node| target.role != Role::Window && node.key != key
        && node.parent.is_some() && node.parent == target.parent
        && { let [nx, ny, nw, nh] = node.bounds; nx >= x && ny >= y && nx + nw <= x + w && ny + nh <= y + h });
    let mut hidden = windows(tree).map(|(_, node)| node).filter(|node| visible(node) && above(node))
        .map(|node| window_rect(node, "input")).collect::<Result<Vec<_>, _>>()?;
    hidden.extend(siblings.map(|node| node.bounds));
    hidden.push(node(tree, "appbar")?.bounds);
    Ok(hidden)
}

/// Where to press a part of the desktop: the middle of its largest exposed rectangle.
pub fn desktop_point(tree: &Tree, key: &str) -> Result<(i32, i32), String> {
    let target = node(tree, key)?;
    click_target(target, (0, 0), &exposed_region(target.bounds, tree.root.bounds, &covers(tree, key)?))
}

/// The squares at a window frame's four corners that its curve cuts, as bwm reports them: no
/// client pixel shows in them. Empty for a square frame.
pub fn cut_corners(tree: &Tree, window: u64) -> Result<Vec<[i64; 4]>, String> {
    let side = node(tree, &format!("content-{window}"))?.value["corners"].as_i64()
        .ok_or("desktop content corners missing")?;
    if side == 0 { return Ok(Vec::new()); }
    let [left, top, width, height] = node(tree, &format!("window-{window}"))?.bounds;
    Ok([left, left + width - side].into_iter()
        .flat_map(|x| [top, top + height - side].map(|y| [x, y, side, side])).collect())
}

/// Compare a client's exposed pixels on the screen with `expected`, which gives the B, G, and R
/// of a content coordinate. Pixels under another window or its shadow, the app bar, the pointer,
/// or the squares the frame's corners cut are not the client's and are left out. Returns how many
/// pixels were compared, and fails when the client has no exposed pixel.
pub fn client_pixels(tree: &Tree, window: u64, screen: Frame<'_>, expected: impl Fn(usize, usize) -> [u8; 4])
    -> Result<u64, String> {
    let key = format!("content-{window}");
    let content = node(tree, &key)?;
    if tree.root.bounds != [0, 0, screen.width as i64, screen.height as i64] {
        return Err(format!("tree-mismatch: desktop is {:?}, the screen {}x{}", tree.root.bounds, screen.width, screen.height));
    }
    let own = node(tree, &format!("window-{window}"))?;
    let z = own.value["z"].as_u64().ok_or("desktop window z missing")?;
    let mut hidden = vec![node(tree, "appbar")?.bounds];
    for (_, other) in windows(tree).filter(|(_, other)| visible(other)
        && other.value["z"].as_u64().is_some_and(|other| other > z)) {
        hidden.push(window_rect(other, "paint")?);
    }
    hidden.extend(tree.children.iter().find(|node| node.key == "pointer").map(|node| node.bounds));
    hidden.extend(cut_corners(tree, window)?);
    let shown = if visible(content) { exposed_region(content.bounds, tree.root.bounds, &hidden) } else { Vec::new() };
    let mut compared = 0;
    for [x0, y0, w, h] in shown {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let (cx, cy) = ((x - content.bounds[0]) as usize, (y - content.bounds[1]) as usize);
                let want = expected(cx, cy);
                let got = screen.pixel(x as usize, y as usize).ok_or("desktop content outside the screen")?;
                if got[..3] != want[..3] {
                    return Err(format!("pixel-mismatch window={window} at content ({cx},{cy}) screen ({x},{y}) expected={:?} shown={:?}",
                        &want[..3], &got[..3]));
                }
                compared += 1;
            }
        }
    }
    if compared == 0 { return Err(format!("tree-mismatch: desktop {key} has no exposed pixel to compare")); }
    Ok(compared)
}
