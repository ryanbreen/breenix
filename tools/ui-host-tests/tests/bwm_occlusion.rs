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
    let gpu = Compositor::open_during(WIDTH, HEIGHT, APPBAR, 1, || ()).0.unwrap_or_else(|e| panic!("{e}"));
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

/// A screen small enough to compose many times.
const SMALL: [i32; 2] = [360, 240];

/// The windows whose next commit changes no pixel of the whole frame.
fn unseen(gpu: &mut Compositor, layers: &[Layer]) -> Vec<u64> {
    let whole = [[0, 0, SMALL[0], SMALL[1]]];
    let mut frame = || {
        gpu.compose(layers, None, &whole).unwrap_or_else(|e| panic!("{e}"));
        shown_pixels()
    };
    let mut last = frame();
    layers.iter().map(|l| l.window_id).filter(|&id| {
        bump(id);
        let next = frame();
        std::mem::replace(&mut last, next) == last
    }).collect()
}

/// The windows that bwm tells the kernel are covered.
fn covered(layers: &[Layer]) -> Vec<u64> {
    compositor::covered(layers, [SMALL[0], SMALL[1] - APPBAR as i32], 1)
}

/// A window whose client has this place and size, in bwm's frame at scale 1.
fn around(id: u64, [x, y, w, h]: [i32; 4]) -> Layer {
    Layer {
        window_id: id,
        frame: Some(Frame { rect: [x - 4, y - 24, x + w + 4, y + h + 4], focused: false, shadow_top: 30 }),
        content: [x, y, w, h],
    }
}

#[test]
fn a_window_is_covered_when_no_pixel_of_its_client_shows() {
    let [width, height] = SMALL;
    let bar = height - APPBAR as i32;
    DISPLAY.set((width as u32, height as u32));
    let mut gpu = Compositor::open_during(width as u32, height as u32, APPBAR, 1, || ()).0.unwrap_or_else(|e| panic!("{e}"));
    let mut check = |what: &str, layers: &[Layer], expected: &[u64]| {
        SCENE.set(layers.iter().map(|l| (l.window_id, l.content[2] as u32, l.content[3] as u32)).collect());
        assert_eq!(covered(layers), expected, "{what}");
        assert_eq!(unseen(&mut gpu, layers), expected, "{what}: the pixels");
    };
    let own = [60, 60, 200, 100];
    check("nothing over it", &[around(2, [10, 40, 300, 140]), around(1, own)], &[]);
    check("one of its own size in its place, whose corners are cut as its own are", &[around(1, own), around(2, own)], &[1]);
    check("only 25 by 25 pixels at its bottom left show",
        &[around(1, own), around(2, [50, 50, 230, 81]), around(3, [89, 50, 190, 130])], &[]);
    check("the other's title bar covers the strip above its client", &[around(1, own), around(2, [50, 68, 230, 120])], &[1]);
    check("a corner that the other's curve leaves out shows", &[around(1, own), around(2, [60, 60, 200, 96])], &[]);
    check("all of its client is behind the app bar", &[around(1, [60, bar, 200, 100])], &[1]);
    check("one row of its client is above the app bar", &[around(1, [60, bar - 1, 200, 100])], &[]);
    check("all of its client is below the screen", &[around(1, [60, height + 5, 200, 100])], &[1]);
    check("its client is past the right edge", &[around(1, [width, 60, 200, 100])], &[1]);
    check("one without a frame that fills the screen covers it",
        &[around(1, own), Layer { window_id: 2, frame: None, content: [0, 0, width, height] }], &[1]);

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: i32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as i32
    };
    let mut some = 0;
    for round in 0..16 {
        let layers: Vec<_> = (1..=4).map(|id| {
            around(id, [20 + next(4) * 8, 40 + next(4) * 8, 140 + next(6) * 8, 80 + next(6) * 8])
        }).collect();
        SCENE.set(layers.iter().map(|l| (l.window_id, l.content[2] as u32, l.content[3] as u32)).collect());
        let hidden = covered(&layers);
        assert_eq!(hidden, unseen(&mut gpu, &layers), "round {round}: {:?}", layers.iter().map(|l| l.content).collect::<Vec<_>>());
        some += hidden.len();
    }
    assert!((6..58).contains(&some), "the random scenes cover some windows, and not others: {some} of 64");
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[0] < r[2] && r[1] < r[3]).then_some(r)
}
