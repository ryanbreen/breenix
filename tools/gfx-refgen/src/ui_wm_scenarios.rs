//! Exercise the scenario oracle with the real desktop producer and widget raster.
#[path = "../../../userspace/programs/src/uitest_suite/proof_wm_checks.rs"]
mod checks;
#[path = "../../../userspace/programs/src/bwm/desktop_tree.rs"]
mod desktop_tree;
#[allow(dead_code)] // Only the chrome's sizes and outline are read here.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
mod look;
#[path = "../../../userspace/programs/src/bwm/stack.rs"]
mod stack;
use crate::{surface::Surface, widgets::Widgets, KeyInput};
use libpixcheck::{Format, Frame};

/// The scene's size, and where the scenario's frames stand, in logical pixels: the second is
/// cascaded 50 down and right of the first.
const SCENE: [i64; 2] = [640, 400];
const FRAMES: [[i64; 2]; 2] = [[30, 38], [80, 88]];

/// A window as bwm's producer reports it: a frame at `at` around the scene, with the chrome of
/// the look in use (BREENIX_LOOK), laid out as bwm's desk.rs lays it out.
fn window(id: u64, title: &str, owner: u32, at: [i64; 2], scale: u32) -> desktop_tree::WindowState<'_> {
    let (l, s) = (look::active(), i64::from(scale));
    let (border, bar) = (l.border_width as i64 * s, l.title_bar_height as i64 * s);
    let [x, y] = at.map(|v| v * s);
    let (w, h) = (SCENE[0] * s + 2 * border, SCENE[1] * s + bar + 2 * border);
    let frame = [x, y, x + w, y + h].map(|v| v as i32);
    let reach = l.reach(frame, scale as i32).map(i64::from);
    let control = |place: i64| {
        let (size, step) = (l.control_size as i64 * s, (l.control_size + l.control_gap) as i64 * s);
        [x + w - border - (place + 1) * step, y + (bar + border - size) / 2, size, size]
    };
    desktop_tree::WindowState {
        id,
        title,
        owner,
        bounds: [x, y, w, h],
        paint: [reach[0], reach[1], reach[2] - reach[0], reach[3] - reach[1]],
        // bwm's resize margin (RESIZE_GRAB in its config.rs), input geometry rather than a look
        // token; the scenario checks carry it through unjudged.
        input: [x - 8 * s, y - 8 * s, w + 16 * s, h + 16 * s],
        content: [x + border, y + bar + border, SCENE[0] * s, SCENE[1] * s],
        corners: if l.rounded(frame, scale as i32) { i64::from(l.radius) * s } else { 0 },
        chrome: Some(desktop_tree::Chrome { title: [x, y, w, bar], close: control(0), maximize: Some((control(1), false)), minimize: control(2) }),
    }
}

/// The scenario's two windows as bwm's producer reports them.
fn project(stack: &stack::Stack, scale: u32, scene: u64) -> libbui::tree::Tree {
    let (l, s) = (look::active(), i64::from(scale));
    let (taskbar, appbar) = (l.taskbar_height as i64 * s, l.appbar_height as i64 * s);
    let bars = desktop_tree::Bars {
        taskbar: [0, 0, 1280 * s, taskbar],
        clock: "",
        clock_bounds: [0; 4],
        appbar: [0, 800 * s - appbar, 1280 * s, appbar],
        buttons: Vec::new(),
        menu: None,
    };
    desktop_tree::build(
        stack,
        [
            window(11, "wm scenario lower", 101, FRAMES[0], scale),
            window(22, "wm scenario upper", 202, FRAMES[1], scale),
        ],
        &bars,
        None,
        [1280 * s, 800 * s],
        scene,
    )
}
fn desktop(scale: u32, top: usize) -> libbui::tree::Tree {
    let mut stack = stack::Stack::new();
    stack.add(11, false);
    stack.add(22, false);
    stack.raise([11, 22][top]);
    project(&stack, scale, 7)
}
fn frame(bytes: &[u8], scale: u32) -> Frame<'_> {
    let s = scale as usize;
    Frame::new(bytes, 1280 * s, 800 * s, 1280 * s * 4, Format::Bgrx).unwrap()
}
/// Where window `index`'s content starts on the screen, as the producer reports it.
fn origin(scale: u32, index: usize) -> (usize, usize) {
    let [x, y, _, _] = window(0, "", 0, FRAMES[index], scale).content;
    (x as usize, y as usize)
}
/// The two scenes composed at their contents, `top`'s over the other's. The chrome is not
/// drawn: the oracle judges pixels inside the contents only.
fn composed(scale: u32, top: usize) -> Vec<u8> {
    let s = scale as usize;
    let mut pixels = vec![0; 1280 * s * 800 * s * 4];
    for index in [1 - top, top] {
        let mut surface = Surface::new(scale);
        Widgets::new().draw(&mut surface);
        let (ox, oy) = origin(scale, index);
        for y in 0..400 * s {
            for x in 0..640 * s {
                let c = surface.get_pixel(x, y);
                let at = ((oy + y) * 1280 * s + ox + x) * 4;
                pixels[at..at + 4].copy_from_slice(&[c.b, c.g, c.r, 255]);
            }
        }
    }
    pixels
}
#[test]
fn desktop_oracle_rejects_missing_raise_focus_and_geometry_lies() {
    for scale in [1, 2] {
        for top in [0, 1] {
            let good = desktop(scale, top);
            let verify = |tree: &libbui::tree::Tree| {
                checks::desktop(
                    tree,
                    [11, 22],
                    [101, 202],
                    scale,
                    [1280 * scale, 800 * scale],
                    top,
                )
            };
            verify(&good).unwrap();
            assert!(verify(&desktop(scale, 1 - top)).is_err());
            for field in ["name", "bounds", "z", "focus", "content", "cascade", "title"] {
                let mut bad = good.clone();
                let part = |bad: &libbui::tree::Tree, key: &str| -> usize {
                    bad.children.iter().position(|n| n.key == key).unwrap()
                };
                match field {
                    "name" => bad.children[1].name.push('x'),
                    "bounds" => bad.children[1].bounds[0] += 1,
                    "z" => bad.children[1].value["z"] = serde_json::json!(0),
                    "focus" => bad.children[1].flags.retain(|f| *f != libbui::tree::Flag::Focused),
                    // The content is not the scene's size.
                    "content" => { let i = part(&bad, "content-22"); bad.children[i].bounds[3] -= 1; }
                    // The second window is not cascaded from the first.
                    "cascade" => { let i = part(&bad, "content-22"); bad.children[i].bounds[0] += 1; }
                    // The title bar reaches into the content.
                    "title" => { let i = part(&bad, "title-11"); bad.children[i].bounds[3] += 100; }
                    _ => unreachable!(),
                }
                assert!(verify(&bad).is_err(), "accepted {field} lie");
            }
        }
    }
}
#[test]
fn text_oracle_refuses_misrouted_or_dropped_input() {
    for scale in [1, 2] {
        let mut lower = Widgets::new();
        let mut upper = Widgets::new();
        lower.key(&KeyInput::text("alpha"));
        checks::entry(&lower.committed_tree(scale), "alpha", scale).unwrap();
        checks::entry(&upper.committed_tree(scale), "", scale).unwrap();
        assert!(checks::entry(&upper.committed_tree(scale), "beta", scale).is_err());
        upper.key(&KeyInput::text("beta"));
        checks::entry(&upper.committed_tree(scale), "beta", scale).unwrap();
        assert!(checks::entry(&lower.committed_tree(scale), "alphabeta", scale).is_err());
    }
}
#[test]
fn structural_screen_oracle_refuses_stale_overlap_and_damaged_exposed_windows() {
    for scale in [1, 2] {
        let s = scale as usize;
        for top in [0, 1] {
            let tree = desktop(scale, top);
            let screen = |pixels: &[u8]| checks::screen(frame(pixels, scale), &tree, [11, 22], scale, top);
            let good = composed(scale, top);
            screen(&good).unwrap();
            assert!(screen(&composed(scale, 1 - top)).is_err());
            // One pixel of each patch, in its scene: lower, upper, and the lower scene's overlap.
            for (index, (x, y)) in [(0, (8, 80)), (1, (628, 300)), (0, (332, 94))] {
                let (ox, oy) = origin(scale, index);
                let mut bad = good.clone();
                let at = ((oy + y * s) * 1280 * s + ox + x * s) * 4;
                bad[at..at + 3].fill(255);
                assert!(screen(&bad).is_err(), "accepted a damaged pixel at scene ({x},{y}) of window {index}");
            }
            // A patch the tree reports covered is refused, not judged.
            let mut covered = tree.clone();
            let upper = covered.children.iter().position(|n| n.key == format!("window-{}", [11, 22][top])).unwrap();
            covered.children[upper].value["paint"] = serde_json::json!([0, 0, 1280 * s, 800 * s]);
            let error = checks::screen(frame(&good, scale), &covered, [11, 22], scale, top).unwrap_err();
            assert!(error.contains("covered"), "{error}");
        }
    }
}

#[test]
fn desktop_oracle_rejects_minimized_and_removed_windows_and_accepts_restored_policy() {
    let mut policy = stack::Stack::new();
    policy.adopt(&[(11, 0, false, false, false), (22, 1, false, true, false)]);
    let project = |policy: &stack::Stack| project(policy, 1, 9);
    let verify = |policy: &stack::Stack, top| {
        checks::desktop(&project(policy), [11, 22], [101, 202], 1, [1280, 800], top)
    };
    verify(&policy, 1).unwrap();
    let mut notices = Vec::new();
    stack::publish_focus(policy.clear_focus(), |notice| notices.push(notice), || ());
    assert_eq!(notices, [stack::FocusNotice::Lost(22)]);
    assert!(project(&policy)
        .children
        .iter()
        .all(|node| !node.flags.contains(&libbui::tree::Flag::Focused)));
    assert!(verify(&policy, 1).is_err());
    policy.raise(22);
    let next = policy.cycle(false).unwrap();
    assert_eq!(next, 11);
    let transition = policy.raise(next);
    let mut notices = Vec::new();
    stack::publish_focus(transition, |notice| notices.push(notice), || ());
    assert_eq!(
        notices,
        [stack::FocusNotice::Lost(22), stack::FocusNotice::Gained(11)]
    );
    assert_eq!(policy.state(11), Some((1, false, true)));
    verify(&policy, 0).unwrap();
    policy.minimize(11);
    assert!(verify(&policy, 1).is_err());
    policy.restore(11);
    verify(&policy, 0).unwrap();
    policy.remove(22);
    assert!(verify(&policy, 0).is_err());
}

#[test]
fn composed_front_accepts_no_change_metadata_and_refuses_stale_pixels() {
    // Pixel front 19 remains generation 7 after metadata-only release ACK 20.
    assert!(checks::front_matches(19, 7, 7, 20, 7));
    assert!(checks::front_matches(19, 7, 7, 19, 7));
    assert!(!checks::front_matches(19, 7, 7, 18, 7), "pre-front projection");
    assert!(!checks::front_matches(19, 7, 7, 20, 6), "stale pixels");
    assert!(!checks::front_matches(19, 7, 7, 20, 8), "uncompared newer pixels");
    assert!(!checks::front_matches(19, 7, 8, 20, 8), "front moved during capture");
}
