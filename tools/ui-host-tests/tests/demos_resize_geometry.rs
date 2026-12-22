//! Drive the production discovery and grip geometry when Icon Kit is created.
use libbreenix::window::abi::{Plain, WinInfo};
use libgfx::bitmap_font;
use serde_json::json;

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
        replace_ui(Ui::for_scale(SCREEN.0, SCREEN.1, scale as usize));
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
            title: [0; 32],
            title_len: 0,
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
