//! Drive the production discovery and geometry: the grips when Icon Kit is created, a title that
//! changes, the title bar's controls, and a window at full size.
use libbreenix::window::abi::{Plain, WinInfo};
use libgfx::bitmap_font;
use serde_json::json;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[path = "../../../userspace/programs/src/guiapps_suite/demo_setup.rs"]
mod demo_setup;
#[path = "../../../userspace/programs/src/biconkit/startup.rs"]
mod icon_kit;

// The desktop modules also provide compositor drawing, transport and actions
// outside the resize case. They are compiled here while only discovery is driven.
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/config.rs"]
mod config;
use config::*;
#[path = "../../../userspace/programs/src/bwm/adopt.rs"]
mod adopt;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/desk.rs"]
mod desk;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/menu.rs"]
mod menu;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/pointer_route.rs"]
mod pointer_route;
#[path = "../../../userspace/programs/src/bwm/geometry.rs"]
mod geometry;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/look.rs"]
mod look;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/gesture.rs"]
mod gesture;
use geometry::ResizeEdge;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/pace.rs"]
mod pace;
#[path = "../../../userspace/programs/src/bwm/placement.rs"]
mod placement;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/render_requirements.rs"]
mod render_requirements;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/session.rs"]
mod session;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/viewer.rs"]
mod viewer;
use session::{Input, WindowInfo};
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/stack.rs"]
mod stack;
use stack::Stack;
#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/switch_plan.rs"]
mod switch_plan;

// Cursor rendering and event delivery are outside a geometry-only traversal.
type Pointer = ();
mod input {
    pub fn retain_windows(_: impl Fn(u64) -> bool) {}

    pub fn send_id(_: u64, _: super::Input) {
        panic!("observing this resize must not deliver any queued gesture");
    }
}

const SCREEN: (usize, usize) = (2560, 1600);

/// bwm has one scale for the whole process. A case holds this while it uses the scale it set.
static SCALE: Mutex<()> = Mutex::new(());

fn at_scale(scale: usize) -> MutexGuard<'static, ()> {
    // A case that failed poisons the lock, and the next one sets its own scale.
    let held = SCALE.lock().unwrap_or_else(PoisonError::into_inner);
    replace_ui(Ui::for_scale(SCREEN.0, SCREEN.1, scale));
    held
}

fn display_window(id: u64, title: &[u8], width: u32, height: u32) -> WindowInfo {
    let mut name = [0; 64];
    name[..title.len()].copy_from_slice(title);
    WindowInfo {
        id,
        title: name,
        title_len: title.len() as u32,
        width,
        height,
        owner_pid: id as u32 + 1,
        x: 0,
        y: 0,
        z: 0,
        flags: 0,
    }
}

#[test]
fn icon_kit_resize_edges_stay_reachable_at_both_scales() {
    for scale in [1, 2] {
        let _scale = at_scale(scale as usize);
        let index = demo_setup::DEMOS
            .iter()
            .position(|(path, _)| *path == b"/usr/bin/biconkit")
            .unwrap();
        let mut infos: Vec<_> = demo_setup::DEMOS[..index]
            .iter()
            .enumerate()
            .map(|(i, (_, title))| display_window(i as u64 + 1, title.as_bytes(), 300, 200))
            .collect();
        let mut windows = Vec::new();
        let mut next_order = 1;
        let mut defaults = std::array::from_fn(|_| desk::WindowDefaults {
            title: [0; 64],
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            valid: false,
        });
        assert!(desk::sync_windows(
            &mut windows,
            SCREEN,
            &mut next_order,
            &mut defaults,
            &infos,
            || Some(0)
        ));
        assert_eq!(windows.len(), 5);

        // Model window creation as an immediate LIST observation by bwm.
        let id = index as u64 + 1;
        let (startup_w, startup_h) = icon_kit::open_window(scale, |title, width, height| {
            assert_eq!(title, demo_setup::DEMOS[index].1.as_bytes());
            infos.push(display_window(id, title, width, height));
            assert!(desk::sync_windows(
                &mut windows,
                SCREEN,
                &mut next_order,
                &mut defaults,
                &infos,
                || Some(0)
            ));
            Ok::<_, ()>((width, height))
        })
        .unwrap();
        assert_eq!((startup_w, startup_h), (600 * scale, 480 * scale));

        let (wanted_w, wanted_h) =
            demo_setup::resize_target(&json!({"demo":"biconkit", "uiScale":scale})).unwrap();
        assert_eq!((wanted_w, wanted_h), (300 * scale, 200 * scale));
        for bottom in [false, true] {
            let frame = &windows[index];
            let grip = libuitest::app::resize_grip(
                &WinInfo {
                    x: frame.content_x(),
                    y: frame.content_y(),
                    width: frame.content_width() as u32,
                    height: frame.content_height() as u32,
                    ..WinInfo::ZERO
                },
                bottom,
            );
            let expected = if bottom {
                ResizeEdge::Bottom
            } else {
                ResizeEdge::Right
            };
            assert!(
                frame.hit_resize_edge(grip.0, grip.1) == Some(expected),
                "scale={scale} bottom={bottom} point={grip:?}"
            );
            assert!(
                (0..SCREEN.0 as i32).contains(&grip.0) && (0..SCREEN.1 as i32).contains(&grip.1),
                "scale={scale} bottom={bottom} drag point {grip:?} outside {SCREEN:?}"
            );
            // The suite finishes the right drag and waits for its applied width
            // before locating the bottom grip on the newly observed geometry.
            if !bottom {
                let origin = (frame.x, frame.y);
                infos[index].width = wanted_w;
                assert!(desk::sync_windows(
                    &mut windows,
                    SCREEN,
                    &mut next_order,
                    &mut defaults,
                    &infos,
                    || Some(0)
                ));
                assert_eq!((windows[index].x, windows[index].y), origin);
                assert_eq!(windows[index].content_width(), wanted_w as usize);
            }
        }
    }
}

/// One desktop under test: the kernel's list of windows, and bwm's record of them.
struct Desktop {
    infos: Vec<WindowInfo>,
    windows: Vec<desk::Window>,
    order: u32,
    defaults: [desk::WindowDefaults; MAX_DEFAULTS],
}

impl Desktop {
    fn new(infos: Vec<WindowInfo>) -> Self {
        let defaults = std::array::from_fn(|_| desk::WindowDefaults {
            title: [0; 64],
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            valid: false,
        });
        let mut desktop = Self { infos, windows: Vec::new(), order: 0, defaults };
        assert!(desktop.sync());
        desktop
    }

    fn sync(&mut self) -> bool {
        desk::sync_windows(&mut self.windows, SCREEN, &mut self.order, &mut self.defaults, &self.infos, || Some(0))
    }

    /// The app takes a new content size.
    fn resize(&mut self, (width, height): (u32, u32)) {
        (self.infos[0].width, self.infos[0].height) = (width, height);
        assert!(self.sync());
    }
}

#[test]
fn a_title_follows_the_app_and_its_window_is_still_known_by_the_first() {
    let _scale = at_scale(2);
    let mut desktop = Desktop::new(vec![display_window(1, b"Gus Kit", 600, 400)]);
    // The kernel's limit, 64 bytes, ending in a character of two.
    let long = format!("{}\u{e9}", "x".repeat(62));
    desktop.infos[0].title.copy_from_slice(long.as_bytes());
    desktop.infos[0].title_len = 64;
    assert!(desktop.sync(), "a new title is drawn");
    assert_eq!(&desktop.windows[0].title[..desktop.windows[0].title_len], long.as_bytes());
    assert!(!desktop.sync(), "the same title is not drawn again");

    (desktop.windows[0].x, desktop.windows[0].y) = (700, 500);
    let last = std::mem::take(&mut desktop.infos);
    assert!(desktop.sync() && last.len() == 1);
    desktop.infos = vec![display_window(2, b"Gus Kit", 600, 400)];
    assert!(desktop.sync());
    assert_eq!((desktop.windows[0].x, desktop.windows[0].y), (700, 500));
}

#[test]
fn a_control_acts_only_when_the_pointer_stays_on_it_until_the_release() {
    use desk::Control;
    let _scale = at_scale(2);
    let desktop = Desktop::new(vec![display_window(1, b"Below", 600, 400), display_window(2, b"Above", 600, 400)]);
    let (windows, mut stack) = (&desktop.windows, Stack::new());
    stack.add(1, false);
    stack.add(2, false);
    let middle = |i: usize, control| {
        let (x, y, w, h) = windows[i].control_rect(control);
        (x + w as i32 / 2, y + h as i32 / 2)
    };
    // Press Close, move through `path`, and release where it ends.
    let acts = |path: &[(i32, i32)]| {
        let at = |&(x, y): &(i32, i32)| desk::control_over(windows, &stack, x, y);
        let mut press = gesture::Press::new(2, Control::Close);
        path.iter().for_each(|point| press.motion(at(point)));
        press.over(path.last().and_then(at))
    };
    let (x, y) = middle(1, Control::Close);
    assert!(acts(&[(x, y)]) && acts(&[(x + 1, y), (x, y)]));
    // Off it onto the title bar, onto its neighbor, onto another window's Close, and onto the desktop.
    let size = px(look().control_size) as i32;
    for off in [(x, y + size), middle(1, Control::Maximize), middle(0, Control::Close), (5, 900)] {
        assert!(!acts(&[off]), "released at {off:?}");
        assert!(!acts(&[off, (x, y)]), "went to {off:?} and came back");
    }
}

#[test]
fn a_floating_panel_has_corners_and_a_shadow_and_a_full_screen_one_has_neither() {
    for scale in [1, 2] {
        let _scale = at_scale(scale);
        let desktop = Desktop::new(vec![display_window(1, b"\x01Launcher", 600, 400),
            display_window(2, b"\x01Login", SCREEN.0 as u32, SCREEN.1 as u32)]);
        let (panel, whole) = (&desktop.windows[0], &desktop.windows[1]);
        // The border line goes around the client, whose place, pixels, and clicks stay the same.
        let ([x0, y0, x1, y1], line) = (panel.frame(), pxi(look().border_line));
        assert_eq!(panel.outline(), Some([x0 - line, y0 - line, x1 + line, y1 + line]));
        assert_eq!(panel.content_rect(), panel.frame());
        assert_eq!(panel.input(), panel.frame());
        assert_eq!(panel.corners(), pxi(look().radius));
        assert!(panel.bounds().1 < y0 - line && panel.bounds().3 > y1 + line, "no room for the shadow");

        assert_eq!((whole.outline(), whole.corners()), (None, 0));
        assert_eq!(whole.bounds(), (0, 0, SCREEN.0 as i32, SCREEN.1 as i32));
    }
}

#[test]
fn the_session_menu_opens_under_its_name_and_keeps_the_windows_below_it_from_the_pointer() {
    use menu::Press;
    let _scale = at_scale(2);
    let bar = px(look().taskbar_height) as i32;
    let name = [0, 0, 160, bar - 2];
    assert_eq!(menu::press(name, (20, 10)), Press::Nothing, "a desktop outside a session has no menu");
    menu::enable();
    assert_eq!(menu::press(name, (400, 10)), Press::Nothing);
    assert_eq!(menu::press(name, (20, 10)), Press::Changed);

    let (panel, item, lit) = menu::open().unwrap();
    assert!(panel[1] >= bar && !lit, "the panel lies over the bar's text");
    let middle = ((item[0] + item[2]) / 2, (item[1] + item[3]) / 2);
    let mut desktop = Desktop::new(vec![display_window(1, b"Below", 600, 400)]);
    (desktop.windows[0].x, desktop.windows[0].y) = (0, bar);
    let mut stack = Stack::new();
    stack.add(1, false);
    assert!(desk::part_at(&desktop.windows, &stack, middle.0, middle.1).is_none());

    // The item lights under the pointer, and a press on the panel's margin is ignored.
    assert_eq!(menu::hover(middle), Some(item));
    assert_eq!(menu::hover(middle), None);
    assert_eq!(menu::hover((panel[0], panel[1])), Some(item));
    assert_eq!(menu::press(name, (panel[0], panel[1])), Press::Nothing);
    // The name closes it again, and so does Escape or a press elsewhere, once.
    assert_eq!(menu::press(name, (20, 10)), Press::Changed);
    assert!(!menu::close());
    assert!(desk::part_at(&desktop.windows, &stack, middle.0, middle.1).is_some());

    assert_eq!(menu::press(name, (20, 10)), Press::Changed);
    assert_eq!(menu::press(name, middle), Press::LogOut);
    assert!(menu::open().is_none());

    // A press in a window reaches it and closes the menu, unless the window held the pointer already.
    use pointer_route::{Action, Content, Router};
    let content = [Content { id: 1, x: 0, y: bar, width: 600, height: 400 }];
    let (inside, outside) = ((500, bar + 300), (1000, bar + 300));
    let mut router = Router::new();
    let mut button = |code, value, at| router.route(&mut stack, &content, 1, at, !menu::takes(at), Action::Button { code, value });
    for (code, at) in [(0x110, inside), (0x111, inside), (0x110, outside)] {
        assert_eq!(menu::press(name, (20, 10)), Press::Changed);
        assert!(!menu::dismiss(&button(code, 1, middle), middle), "a press on the panel is the menu's");
        button(code, 0, middle);
        let press = button(code, 1, at);
        assert_eq!(press.notices.iter().any(|notice| notice.id == 1), at == inside);
        assert!(menu::dismiss(&press, at) && menu::open().is_none(), "button {code:#x} at {at:?} left the menu open");
        assert!(!menu::dismiss(&button(code, 0, at), at));
    }
    button(0x111, 1, inside);
    assert_eq!(menu::press(name, (20, 10)), Press::Changed);
    assert!(!menu::dismiss(&button(0x110, 1, outside), outside));
    assert!(menu::close());
}

#[test]
fn maximize_fills_the_room_between_the_bars_and_restore_goes_back() {
    for (scale, screen) in [(1, SCREEN), (2, SCREEN), (2, (4112, 2516))] {
        let _scale = at_scale(scale);
        replace_ui(Ui::for_scale(screen.0, screen.1, scale));
        let work = ui().layout.work;
        let mut desktop = Desktop::new(vec![display_window(1, b"Terminal", 600, 400)]);
        let start = desktop.windows[0].frame();

        // It moves when its app takes the size, and not before.
        let full = desktop.windows[0].toggle_full().unwrap();
        assert_eq!(desktop.windows[0].frame(), start);
        desktop.resize(full);
        let filled = [work.x, work.y, work.x + work.width as i32, work.y + work.height as i32];
        assert_eq!(desktop.windows[0].frame(), filled);
        assert_eq!(desktop.windows[0].toggle_full(), Some((600, 400)));
        desktop.resize((600, 400));
        assert_eq!(desktop.windows[0].frame(), start);
        assert!(desktop.windows[0].back.is_none());

        // A terminal stops at a whole row, and still goes back.
        desktop.windows[0].toggle_full().unwrap();
        desktop.resize((full.0 - 3, full.1 - 7));
        assert_eq!((desktop.windows[0].x, desktop.windows[0].y), (work.x, work.y));
        assert_eq!(desktop.windows[0].toggle_full(), Some((600, 400)));
        desktop.resize((600, 400));

        // An app that keeps its size keeps its place, whatever size it takes for itself later.
        desktop.windows[0].toggle_full().unwrap();
        assert!(!desktop.sync());
        desktop.resize((500, 300));
        assert_eq!(desktop.windows[0].frame()[..2], start[..2]);
        assert!(desktop.windows[0].back.is_none());
    }
}
