//! bwm's compositor draws a layer where the opaque windows above it leave it showing. These
//! cases run its streams on pixel buffers and judge the frames with bwm's own frame check.
extern crate libbreenix as breenix;
extern crate self as libbreenix;
extern crate self as libgfx;
extern crate self as libuitest;

include!("bwm_occlusion/runtime.rs");
#[allow(dead_code)] // The path-included modules also implement rendering and input policy outside this workload.
#[path = "../../../userspace/programs/src/bwm/compositor.rs"]
mod compositor;
#[allow(dead_code)] // The look's other tokens are drawn elsewhere.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
mod look;
#[allow(dead_code)] // The pacing policy is exercised in bwm_latency_pacing.rs.
#[path = "../../../userspace/programs/src/bwm/pace.rs"]
mod pace;
#[allow(dead_code)] // Includes the chrome pipeline catalogue too.
#[path = "../../../userspace/programs/src/bwm/render_requirements.rs"]
mod render_requirements;
mod session {
    pub fn timing(serial: u64) -> Result<super::pace::Timing, String> {
        Ok(super::pace::Timing { presented_ns: serial, period_ns: 0, prepare_ns: 1, lead_ns: 0 })
    }
}

use compositor::{Compositor, Frame, Layer};

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;
const APPBAR: u32 = 36;

/// A framed window with its content inside the frame's band and title bar.
fn framed(id: u64, x: i32, y: i32, focused: bool) -> Layer {
    Layer {
        window_id: id,
        frame: Some(Frame { rect: [x, y, x + 300, y + 240], focused, shadow_top: 30 }),
        content: [x + 4, y + 24, 292, 212],
    }
}

fn xyxy(content: [i32; 4]) -> [i32; 4] {
    [content[0], content[1], content[0] + content[2], content[1] + content[3]]
}

/// Bottom to top: four cascaded framed windows with a chromeless window among them, and a
/// focused window above them that runs under the app bar. Window 2's client is smaller than
/// its content area.
fn scene() -> (Compositor, Vec<Layer>) {
    DISPLAY.set((WIDTH, HEIGHT));
    SCENE.set(vec![(1, 292, 212), (5, 160, 120), (2, 200, 150), (3, 292, 212), (4, 292, 212), (6, 292, 212)]);
    let layers = vec![
        framed(1, 60, 60, false),
        Layer { window_id: 5, frame: None, content: [330, 150, 160, 120] },
        framed(2, 110, 110, false),
        framed(3, 160, 160, false),
        framed(4, 210, 210, false),
        framed(6, 450, 400, true),
    ];
    let gpu = Compositor::open(WIDTH, HEIGHT, APPBAR, 1).unwrap_or_else(|e| panic!("{e}"));
    (gpu, layers)
}

fn compose_and_check(gpu: &mut Compositor, layers: &[Layer], damage: &[[i32; 4]], step: &str) {
    compose_and_check_area(gpu, layers, damage, [0, 0, WIDTH, HEIGHT], step);
}

/// Compose with `damage`, then require bwm's frame check to pass over `area`.
fn compose_and_check_area(gpu: &mut Compositor, layers: &[Layer], damage: &[[i32; 4]], area: [u32; 4], step: &str) {
    gpu.compose(layers, None, damage).unwrap_or_else(|e| panic!("{step}: {e}"));
    match gpu.check_area(layers[0].window_id, layers, None, area, false) {
        Ok((pixels, _)) => assert_eq!(pixels, ((area[2] - area[0]) * (area[3] - area[1])) as u64, "{step}"),
        Err(compositor::CheckError::Moved(e) | compositor::CheckError::Failed(e)) => panic!("{step}: {e}"),
    }
}

fn bump(id: u64) {
    COMMITS.with_borrow_mut(|c| *c.entry(id).or_insert(1) += 1);
}

#[test]
fn culled_frames_show_what_bwms_frame_check_expects() {
    let (mut gpu, mut layers) = scene();
    compose_and_check(&mut gpu, &layers, &[], "the first, whole frame");
    // Each client changes under the windows above it, and its content area is redrawn.
    for index in 0..layers.len() {
        let id = layers[index].window_id;
        bump(id);
        compose_and_check(&mut gpu, &layers, &[xyxy(layers[index].content)], &format!("window {id}'s new commit"));
    }
    // A window moves beneath others: its old and new reach, shadows included, are redrawn.
    let old = look::active().reach(layers[2].frame.unwrap().rect, 1);
    layers[2] = framed(2, 140, 130, false);
    let new = look::active().reach(layers[2].frame.unwrap().rect, 1);
    compose_and_check(&mut gpu, &layers, &[old, new], "window 2 moved");
    // The top window takes focus away, so its shadow and ring change over the others.
    let top = layers.len() - 1;
    layers[top].frame.as_mut().unwrap().focused = false;
    let reach = look::active().reach(layers[top].frame.unwrap().rect, 1);
    compose_and_check(&mut gpu, &layers, &[reach], "the top window lost focus");
}

#[test]
fn a_frame_inside_the_top_windows_content_draws_only_that_content() {
    let (mut gpu, layers) = scene();
    compose_and_check(&mut gpu, &layers, &[], "the first, whole frame");
    // Window 6's shadow reaches window 4's lower right; above that, window 4 is topmost over
    // its own content, so the layers beneath it cannot show there.
    let content = [220, 240, 400, 360];
    let inside = |outer: [i32; 4]| outer[0] <= content[0] && outer[1] <= content[1] && content[2] <= outer[2] && content[3] <= outer[3];
    assert!(inside(xyxy(layers[4].content)));
    assert!(overlap(look::active().reach(layers[5].frame.unwrap().rect, 1), content).is_none());
    bump(4);
    // Only that part of the client changed, so the check covers only it.
    compose_and_check_area(&mut gpu, &layers, &[content], content.map(|v| v as u32), "window 4's new commit");
    let stream = STREAM.with_borrow(|s| s.clone());
    let all = writes(&stream);
    // The last write copies the scene to the scanout.
    let (scene_writes, _) = all.split_at(all.len() - 1);
    let sources: Vec<u64> = scene_writes.iter()
        .filter(|w| w.scissor.map_or(Some(w.rect), |s| overlap(w.rect, s)).and_then(|r| overlap(r, content)).is_some())
        .map(|w| w.source).collect();
    assert_eq!(sources, [SAMPLE + 4], "the frame drew beneath window 4's opaque content");
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[0] < r[2] && r[1] < r[3]).then_some(r)
}
