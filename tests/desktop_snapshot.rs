//! Desktops compared by structure: bwm's projection of its stack, read through libuitest.
//!
//! The cases that read positions run at two unlike geometries, so a size of the chrome written
//! into one fails at the other.
#[path = "../userspace/programs/src/bwm/desktop_tree.rs"]
mod desktop_tree;
#[allow(dead_code)] // Only its order, focus and minimized state are used here.
#[path = "../userspace/programs/src/bwm/stack.rs"]
mod stack;

use desktop_tree::{Bars, Chrome, WindowState};
use libbui::tree::{Flag, Tree};
use libpixcheck::{Format, Frame};
use libuitest::desktop::{client_pixels, desktop_point, expect_desktop};
use libuitest::desktop_snapshot;
use serde_json::json;
use stack::Stack;

const SCREEN: [i64; 2] = [400, 300];
const CLIENT: [i64; 2] = [160, 100];

/// Chrome sizes: the title bar, the frame, the corner, the shadow, the bars, and the resize margin.
#[derive(Clone, Copy)]
struct Sizes { title: i64, border: i64, corner: i64, shadow: i64, bar: i64, grab: i64 }
const SIZES: [Sizes; 2] = [
    Sizes { title: 20, border: 2, corner: 8, shadow: 12, bar: 20, grab: 4 },
    Sizes { title: 31, border: 5, corner: 15, shadow: 25, bar: 28, grab: 8 },
];

impl Sizes {
    fn window(self, id: u64, title: &'static str, [x, y]: [i64; 2]) -> WindowState<'static> {
        let (b, t, s) = (self.border, self.title, self.shadow);
        let frame = [x, y, CLIENT[0] + 2 * b, CLIENT[1] + 2 * b + t];
        let button = |place: i64| [x + frame[2] - place * 14, y + 4, 10, 10];
        WindowState { id, title, owner: 100 + id as u32, bounds: frame,
            paint: [x - s, y - s, frame[2] + 2 * s, frame[3] + 2 * s],
            input: [x - self.grab, y - self.grab, frame[2] + 2 * self.grab, frame[3] + 2 * self.grab],
            content: [x + b, y + t + b, CLIENT[0], CLIENT[1]], corners: self.corner,
            chrome: Some(Chrome { title: [x, y, frame[2], t], close: button(1),
                maximize: Some((button(2), false)), minimize: button(3) }) }
    }

    /// Two overlapping windows, "Lower" at (30, 40) and "Upper" 50 pixels along each axis.
    fn desktop(self, stack: &Stack, clock: &str) -> Tree { self.pair(stack, clock, [80, 90]) }

    /// "Lower" at (30, 40) and "Upper" at `upper`.
    fn pair(self, stack: &Stack, clock: &str, upper: [i64; 2]) -> Tree {
        let bar = self.bar;
        let bars = Bars { taskbar: [0, 0, SCREEN[0], bar], clock, clock_bounds: [300, 0, 90, bar - 1],
            appbar: [0, SCREEN[1] - bar, SCREEN[0], bar],
            buttons: vec![(1, [4, SCREEN[1] - bar + 2, 50, 14]), (2, [60, SCREEN[1] - bar + 2, 50, 14])], menu: None };
        desktop_tree::build(stack, [self.window(1, "Lower", [30, 40]), self.window(2, "Upper", upper)],
            &bars, Some(("arrow", [380, 60, 12, 18])), SCREEN, 5)
    }
}

fn two() -> Stack {
    let mut stack = Stack::new();
    stack.add(1, false);
    stack.add(2, false);
    stack
}

fn pattern(window: u64, x: usize, y: usize) -> [u8; 4] { [window as u8 * 50, x as u8, y as u8, 255] }

/// The screen as a compositor would show the tree: the windows from the bottom up, each darkening
/// what its shadow reaches, with another colour where its corners are cut.
fn screen(tree: &Tree) -> Vec<u8> {
    let mut pixels = vec![0u8; (SCREEN[0] * SCREEN[1] * 4) as usize];
    let mut fill = |[x, y, w, h]: [i64; 4], colour: &dyn Fn(i64, i64, &mut [u8])| {
        for (px, py) in (y.max(0)..(y + h).min(SCREEN[1])).flat_map(|py| (x.max(0)..(x + w).min(SCREEN[0])).map(move |px| (px, py))) {
            let at = ((py * SCREEN[0] + px) * 4) as usize;
            colour(px, py, &mut pixels[at..at + 4]);
        }
    };
    for (id, window) in libuitest::desktop::windows(tree).filter(|(_, node)| node.flags.contains(&Flag::Visible)) {
        let content = tree.children.iter().find(|node| node.key == format!("content-{id}")).unwrap();
        let paint: [i64; 4] = std::array::from_fn(|i| window.value["paint"][i].as_i64().unwrap());
        fill(paint, &|_, _, p| p[..3].iter_mut().for_each(|c| *c /= 2));
        fill(window.bounds, &|_, _, p| p.copy_from_slice(&[9, 9, 9, 255]));
        let [x, y, ..] = content.bounds;
        fill(content.bounds, &|px, py, p| p.copy_from_slice(&pattern(id, (px - x) as usize, (py - y) as usize)));
        let side = content.value["corners"].as_i64().unwrap();
        let [x, y, w, h] = window.bounds;
        for corner in [[x, y + h - side, side, side], [x + w - side, y + h - side, side, side]] {
            fill(corner, &|_, _, p| p.copy_from_slice(&[200, 0, 200, 255]));
        }
    }
    for key in ["appbar", "pointer"] {
        let node = tree.children.iter().find(|node| node.key == key).unwrap();
        fill(node.bounds, &|_, _, p| p.copy_from_slice(&[7, 7, 7, 255]));
    }
    pixels
}

#[test]
fn a_snapshot_states_order_focus_text_and_buttons_and_names_what_differs() {
    for sizes in SIZES {
        let mut stack = two();
        let both = desktop_snapshot(&sizes.desktop(&stack, "07:58:11 ET")).unwrap();
        let expected = json!({
            "windows": [{"title":"Lower","owner":101,"focused":false,"minimized":false},
                        {"title":"Upper","owner":102,"focused":true,"minimized":false}],
            "clock": "07:58:11 ET",
            "buttons": [{"label":"Lower","focused":false,"minimized":false},
                        {"label":"Upper","focused":true,"minimized":false}],
            "pointer": "arrow"});
        expect_desktop(&expected, &both).unwrap();
        // Each kind of difference is reported by its place in the structure.
        for (change, place) in [
            (json!({"windows":[{"title":"Upper"},{}]}), "desktop.windows[0].title"),
            (json!({"windows":[{"focused":true},{}]}), "desktop.windows[0].focused"),
            (json!({"windows":[{},{"frame":[0,0,1,1]}]}), "desktop.windows[1].frame[0]"),
            (json!({"windows":[{}]}), "desktop.windows"),
            (json!({"clock":"07:58:12 ET"}), "desktop.clock"),
            (json!({"buttons":[{"minimized":true},{}]}), "desktop.buttons[0].minimized"),
            (json!({"titel":null}), "desktop.titel"),
        ] {
            let error = expect_desktop(&change, &both).unwrap_err();
            assert!(error.starts_with(&format!("tree-mismatch: {place} ")), "{error}");
        }
        // Raising reorders and refocuses, and leaves the frames where they were.
        stack.raise(1);
        let raised = desktop_snapshot(&sizes.desktop(&stack, "07:58:11 ET")).unwrap();
        assert!(expect_desktop(&expected, &raised).is_err());
        expect_desktop(&json!({"windows":[{"title":"Upper","frame":both["windows"][1]["frame"]},
            {"title":"Lower","focused":true,"frame":both["windows"][0]["frame"]}]}), &raised).unwrap();
        stack.minimize(1);
        let hidden = desktop_snapshot(&sizes.desktop(&stack, "")).unwrap();
        expect_desktop(&json!({"clock":"", "windows":[{"title":"Upper","focused":true},{"title":"Lower","minimized":true,"focused":false}],
            "buttons":[{"minimized":true,"focused":false},{"focused":true}]}), &hidden).unwrap();
    }
}

#[test]
fn a_desktop_with_a_part_missing_cut_short_or_out_of_place_is_refused() {
    let good = SIZES[0].desktop(&two(), "07:58:11 ET");
    desktop_snapshot(&good).unwrap();
    let at = |key: &str| good.children.iter().position(|node| node.key == key).unwrap();
    for key in ["content-1", "title-2", "close-2", "minimize-1", "taskbar", "clock", "appbar"] {
        let mut tree = good.clone();
        tree.children.remove(at(key));
        assert!(desktop_snapshot(&tree).is_err(), "accepted a desktop without {key}");
    }
    // Outside what holds it, or over the client.
    for (key, axis, by) in [("title-1", 0, -1), ("close-1", 0, 60), ("content-2", 1, 60), ("title-2", 1, 5),
        ("clock", 1, 5), ("app-1", 1, -20)] {
        let mut tree = good.clone();
        tree.children[at(key)].bounds[axis] += by;
        assert!(desktop_snapshot(&tree).is_err(), "accepted {key} out of place");
    }
    // A window whose state contradicts itself or its place: the upper one minimized yet shown
    // and fully clipped, two windows at one z, or two focused.
    let mut stack = two();
    stack.minimize(2);
    let hidden = SIZES[0].desktop(&stack, "");
    desktop_snapshot(&hidden).unwrap();
    let upper = hidden.children.iter().position(|node| node.key == "window-2").unwrap();
    let lies: [(&str, &dyn Fn(&mut Tree)); 4] = [
        ("a minimized window shown", &|tree| {
            let node = &mut tree.children[upper];
            node.flags.push(Flag::Visible);
            node.clip = node.bounds;
        }),
        ("a minimized window shown at z 0", &|tree| {
            let node = &mut tree.children[upper];
            node.flags.push(Flag::Visible);
            node.clip = node.bounds;
            node.value["z"] = json!(0);
        }),
        ("two windows at one z", &|tree| tree.children[upper].value["z"] = json!(0)),
        ("a minimized window's part shown", &|tree| {
            let at = tree.children.iter().position(|node| node.key == "content-2").unwrap();
            tree.children[at].flags.push(Flag::Visible);
        }),
    ];
    for (lie, apply) in lies {
        let mut tree = hidden.clone();
        apply(&mut tree);
        assert!(desktop_snapshot(&tree).is_err(), "accepted {lie}");
    }
    let mut tree = good.clone();
    tree.children[0].flags.push(Flag::Focused);
    assert!(desktop_snapshot(&tree).is_err(), "accepted two focused windows");
    tree = good.clone();
    tree.children[1].clip[2] -= 1;
    assert!(desktop_snapshot(&tree).is_err(), "accepted a shown window clipped inside the screen");
    let mut bytes = vec![0; 2500];
    good.write(&mut bytes).unwrap();
    assert!(desktop_snapshot(&Tree::parse(&bytes).unwrap()).is_err(), "accepted a truncated tree");
}

#[test]
fn a_press_lands_on_the_exposed_part_and_never_on_a_window_over_it() {
    for sizes in SIZES {
        let mut stack = two();
        let tree = sizes.desktop(&stack, "07:58:11 ET");
        let inside = |tree: &Tree, key: &str| {
            let (x, y) = desktop_point(tree, key).unwrap();
            let [left, top, w, h] = tree.children.iter().find(|node| node.key == key).unwrap().bounds;
            let (x, y) = (i64::from(x), i64::from(y));
            assert!(x >= left && x < left + w && y >= top && y < top + h, "{key}: ({x}, {y})");
            (x, y)
        };
        for key in ["title-1", "close-1", "minimize-2", "app-2", "clock"] { inside(&tree, key); }
        // The lower window's content is half covered: the point is clear of the upper frame.
        let (x, y) = inside(&tree, "content-1");
        let [left, top, ..] = tree.children[1].bounds;
        assert!(x < left || y < top, "({x}, {y}) is on the upper window");
        stack.minimize(2);
        let tree = sizes.desktop(&stack, "");
        assert!(desktop_point(&tree, "close-2").is_err(), "a minimized window's control took a press");
        inside(&tree, "app-2");
    }
}

#[test]
fn a_press_stays_out_of_the_resize_margin_of_a_window_over_it() {
    // The upper window's margin takes clicks beside its frame: a press on the lower window's
    // close control there resized the upper window instead.
    for sizes in SIZES {
        let close = |tree: &Tree| tree.children.iter().find(|node| node.key == "close-1").unwrap().bounds;
        let lower = close(&sizes.pair(&two(), "", [80, 90]));
        // Upper's frame starts past the control's middle, its margin reaching back over it.
        let tree = sizes.pair(&two(), "", [lower[0] + sizes.grab * 3 / 2, 40]);
        desktop_snapshot(&tree).unwrap();
        let (x, y) = desktop_point(&tree, "close-1").unwrap();
        let (x, y) = (i64::from(x), i64::from(y));
        let [cx, cy, cw, ch] = close(&tree);
        assert!(x >= cx && x < cx + cw && y >= cy && y < cy + ch, "({x}, {y}) is off close-1");
        let input: Vec<i64> = tree.children[1].value["input"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
        assert!(!(x >= input[0] && x < input[0] + input[2] && y >= input[1] && y < input[1] + input[3]),
            "the press ({x}, {y}) is in the upper window's input {input:?}");
    }
}

#[test]
fn a_title_press_is_clear_of_the_window_s_controls() {
    // Under the alternate look the minimize control began at the title bar's middle, so a press
    // there minimized the window instead of moving it (window-manager geometry/drag-move).
    for sizes in SIZES {
        let mut tree = sizes.desktop(&two(), "07:58:11 ET");
        let at = |tree: &Tree, key: &str| tree.children.iter().position(|node| node.key == key).unwrap();
        let [left, top, width, _] = tree.children[at(&tree, "title-2")].bounds;
        let minimize = at(&tree, "minimize-2");
        tree.children[minimize].bounds[0] = left + width / 2;
        desktop_snapshot(&tree).unwrap();
        let (x, y) = desktop_point(&tree, "title-2").unwrap();
        let (x, y) = (i64::from(x), i64::from(y));
        assert!(x >= left && x < left + width && y >= top, "({x}, {y}) is off the title bar");
        for key in ["minimize-2", "close-2"] {
            let [cx, cy, cw, ch] = tree.children[at(&tree, key)].bounds;
            assert!(!(x >= cx && x < cx + cw && y >= cy && y < cy + ch), "the title press ({x}, {y}) is on {key}");
        }
    }
}

#[test]
fn client_pixels_judge_only_what_the_client_shows() {
    for sizes in SIZES {
        let stack = two();
        let tree = sizes.desktop(&stack, "07:58:11 ET");
        let pixels = screen(&tree);
        let judge = |tree: &Tree, pixels: &[u8], id: u64| {
            let (w, h) = (SCREEN[0] as usize, SCREEN[1] as usize);
            client_pixels(tree, id, Frame::new(pixels, w, h, w * 4, Format::Bgrx).unwrap(), |x, y| pattern(id, x, y))
        };
        let (lower, upper) = (judge(&tree, &pixels, 1).unwrap(), judge(&tree, &pixels, 2).unwrap());
        assert!(lower > 1000 && upper > lower, "compared {lower} and {upper} pixels");
        // One wrong pixel is found in what each client shows, and ignored where the upper
        // window's shadow falls on the lower one.
        let wrong = |x: i64, y: i64| { let mut bad = pixels.clone(); bad[((y * SCREEN[0] + x) * 4) as usize] ^= 1; bad };
        let [left, top, ..] = tree.children[1].bounds;
        assert_eq!(judge(&tree, &wrong(left - 1, top), 1), Ok(lower));
        for id in [1, 2] {
            let [x, y, ..] = tree.children.iter().find(|node| node.key == format!("content-{id}")).unwrap().bounds;
            let bad = wrong(x, y);
            assert!(judge(&tree, &bad, id).unwrap_err().contains(&format!("screen ({x},{y})")));
        }
        // Pixels of the other stacking are the wrong client's.
        let mut raised = two();
        raised.raise(1);
        assert!(judge(&tree, &screen(&sizes.desktop(&raised, "")), 2).is_err());
        // A minimized client has no pixel to compare, which fails.
        let mut hidden = two();
        hidden.minimize(1);
        assert!(judge(&sizes.desktop(&hidden, ""), &pixels, 1).is_err());
    }
}
