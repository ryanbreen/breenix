// Host GPU boundary with pixels: targets are real buffers, and the streams bwm submits and
// composes run through a small interpreter of the commands bwm's compositor emits (BEGIN,
// CLEAR, SCISSOR, COPY, DRAW SOLID, and the COPY and OVER catalogue draws). Readback, the
// desktop surface and CAPTURE serve those pixels, so bwm's own frame check judges the frames.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub mod startup {
    pub fn mark(_: &str) {}
    pub fn at(_: &str, _: u64) {}
}
pub mod ui_clock {
    pub fn configured() -> bool {
        false
    }
}
pub mod input {
    pub use breenix::input::{kind, syn, Event};
}
mod chrome {
    pub(super) fn background_runs(_: usize, _: usize, _: impl FnMut(u32, &[[i32; 4]])) {
        panic!("background painting is outside the occlusion fixture");
    }
}
pub mod errno {
    #[derive(Debug)]
    pub enum Errno {
        EINVAL,
    }
}
pub mod error {
    #[derive(Debug)]
    pub enum Error {
        Os(super::errno::Errno),
    }
    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{self:?}")
        }
    }
}
pub mod time {
    pub struct Time(u128);
    impl Time {
        pub fn as_nanos(&self) -> u128 {
            self.0
        }
    }
    pub fn now_monotonic() -> Result<Time, i64> {
        let ns = super::CLOCK.get();
        super::CLOCK.set(ns + 5);
        Ok(Time(ns))
    }
    pub fn sleep_ms(_: u64) -> Result<(), i64> {
        Ok(())
    }
}

/// A target: width, height and B8G8R8A8 pixels as little-endian words (0xAARRGGBB).
pub struct Image {
    pub width: i32,
    pub height: i32,
    pub px: Vec<u32>,
}

thread_local! {
    static CLOCK: Cell<u128> = const { Cell::new(0) };
    static NEXT: Cell<u64> = const { Cell::new(100) };
    static SURFACES: Cell<u64> = const { Cell::new(0) };
    static SERIAL: Cell<u64> = const { Cell::new(0) };
    static TARGETS: RefCell<HashMap<u64, Image>> = RefCell::new(HashMap::new());
    static SHOWN: Cell<u64> = const { Cell::new(0) };
    /// The windows the scene snapshot names: id, width, height. Window `id` samples `SAMPLE + id`.
    pub static SCENE: RefCell<Vec<(u64, u32, u32)>> = const { RefCell::new(Vec::new()) };
    /// Each window's commit; a window absent here is at commit 1.
    pub static COMMITS: RefCell<HashMap<u64, u64>> = RefCell::new(HashMap::new());
    pub static DISPLAY: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    /// The last composed stream.
    pub static STREAM: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}
pub const SAMPLE: u64 = 1_000;
pub const DESKTOP_HANDLE: u64 = 50;

pub fn commit(id: u64) -> u64 {
    COMMITS.with_borrow(|c| c.get(&id).copied().unwrap_or(1))
}

/// The desktop target D's pixel: frames and wallpaper are just an opaque pattern here.
pub fn desktop_pixel(x: i32, y: i32) -> u32 {
    0xff00_0000 | ((x * 7 + y * 3) as u32 & 0xff) << 16 | ((x ^ y) as u32 & 0xff) << 8 | 0x40
}
/// Window `id`'s pixel at texel `(x, y)` in commit `commit`.
pub fn client_pixel(id: u64, commit: u64, x: i32, y: i32) -> u32 {
    0xff00_0000 | ((id * 50 + commit * 13) as u32 & 0xff) << 16 | ((x + y) as u32 & 0xff) << 8 | (y as u32 & 0xff)
}

fn new_target(width: u32, height: u32) -> u64 {
    let handle = NEXT.get();
    NEXT.set(handle + 1);
    let image = Image { width: width as i32, height: height as i32, px: vec![0; (width * height) as usize] };
    TARGETS.with_borrow_mut(|t| t.insert(handle, image));
    handle
}

/// The pixel a source shows at `(x, y)`: a target's, the desktop's or a client sample's.
fn source_pixel(targets: &HashMap<u64, Image>, handle: u64, x: i32, y: i32) -> Option<u32> {
    if let Some(image) = targets.get(&handle) {
        return (x >= 0 && y >= 0 && x < image.width && y < image.height).then(|| image.px[(y * image.width + x) as usize]);
    }
    if handle == DESKTOP_HANDLE {
        let (w, h) = DISPLAY.get();
        return (x >= 0 && y >= 0 && x < w as i32 && y < h as i32).then(|| desktop_pixel(x, y));
    }
    let id = handle.checked_sub(SAMPLE)?;
    let (_, w, h) = SCENE.with_borrow(|s| s.iter().copied().find(|w| w.0 == id))?;
    (x >= 0 && y >= 0 && x < w as i32 && y < h as i32).then(|| client_pixel(id, commit(id), x, y))
}

/// One write a stream makes: its target, its source (0 for a solid fill), its rectangle and
/// the scissor that limits it (a region copy ignores the scissor).
pub struct Write {
    pub target: u64,
    pub source: u64,
    pub rect: [i32; 4],
    pub scissor: Option<[i32; 4]>,
}

/// The pixels of the target that the last frame shows.
pub fn shown_pixels() -> Vec<u32> {
    TARGETS.with_borrow(|t| t[&SHOWN.get()].px.clone())
}

/// The writes of a stream, in order.
pub fn writes(words: &[u32]) -> Vec<Write> {
    use gpu_abi::{draw, stream::cmd};
    let (mut target, mut scissor, mut out, mut at) = (0u64, None, Vec::new(), 0);
    while at < words.len() {
        let (op, len) = (words[at], words[at + 1] as usize);
        let w = &words[at..at + len];
        let handle = |lo: usize| w[lo] as u64 | (w[lo + 1] as u64) << 32;
        match op {
            cmd::BEGIN => (target, scissor) = (handle(2), None),
            cmd::SCISSOR => scissor = Some([w[2], w[3], w[4], w[5]].map(|v| v as i32)),
            cmd::CLEAR => out.push(Write { target, source: 0, rect: [0, 0, i32::MAX, i32::MAX], scissor: None }),
            cmd::COPY => {
                let [dx, dy, cw, ch] = [w[10], w[11], w[6], w[7]].map(|v| v as i32);
                out.push(Write { target: handle(8), source: handle(2), rect: [dx, dy, dx + cw, dy + ch], scissor: None });
            }
            cmd::DRAW => {
                for r in w[5..].chunks_exact(4) {
                    out.push(Write { target, source: 0, rect: [r[0], r[1], r[2], r[3]].map(|v| v as i32), scissor });
                }
            }
            draw::COMMAND => {
                for i in w[draw::HEADER..].chunks_exact(draw::INSTANCE) {
                    out.push(Write { target, source: handle(4), rect: [i[0], i[1], i[2], i[3]].map(|v| v as i32), scissor });
                }
            }
            other => panic!("command {other} is outside the fixture"),
        }
        at += len;
    }
    out
}

/// Run a stream against the targets, as the device would.
pub fn execute(words: &[u32]) {
    use gpu_abi::{draw, pipeline, stream::cmd};
    TARGETS.with_borrow_mut(|targets| {
        let (mut target, mut scissor) = (0u64, None::<[i32; 4]>);
        let mut at = 0;
        while at < words.len() {
            let (op, len) = (words[at], words[at + 1] as usize);
            let w = &words[at..at + len];
            let handle = |lo: usize| w[lo] as u64 | (w[lo + 1] as u64) << 32;
            match op {
                cmd::BEGIN => (target, scissor) = (handle(2), None),
                cmd::SCISSOR => scissor = Some([w[2], w[3], w[4], w[5]].map(|v| v as i32)),
                cmd::CLEAR => targets.get_mut(&target).expect("clear target").px.fill(w[2]),
                cmd::COPY => {
                    // Region copies ignore the scissor.
                    let (source, destination) = (handle(2), handle(8));
                    let [sx, sy, cw, ch] = [w[4], w[5], w[6], w[7]].map(|v| v as i32);
                    let [dx, dy] = [w[10], w[11]].map(|v| v as i32);
                    for y in 0..ch {
                        for x in 0..cw {
                            let pixel = source_pixel(targets, source, sx + x, sy + y).expect("copy source in range");
                            let image = targets.get_mut(&destination).expect("copy destination");
                            let (px, py) = (dx + x, dy + y);
                            assert!(px >= 0 && py >= 0 && px < image.width && py < image.height, "copy outside its destination");
                            image.px[(py * image.width + px) as usize] = pixel;
                        }
                    }
                }
                cmd::DRAW => {
                    assert_eq!(w[2], pipeline::SOLID, "only SOLID rectangle draws");
                    for r in w[5..].chunks_exact(4) {
                        paint(targets, target, scissor, [r[0], r[1], r[2], r[3]].map(|v| v as i32), |_, _, _| w[3]);
                    }
                }
                draw::COMMAND => {
                    let (pipe, texture) = (w[2], handle(4));
                    for i in w[draw::HEADER..].chunks_exact(draw::INSTANCE) {
                        let rect = [i[0], i[1], i[2], i[3]].map(|v| v as i32);
                        let p = [i[4], i[5], i[6], i[7]].map(|v| v as i32);
                        match pipe {
                            pipeline::COPY => paint(targets, target, scissor, rect, |t, x, y| {
                                source_pixel(t, texture, x + p[0], y + p[1]).expect("copy texel in range")
                            }),
                            pipeline::OVER => paint(targets, target, scissor, rect, |t, x, y| {
                                let src = source_pixel(t, texture, p[2] + x - p[0], p[3] + y - p[1]).expect("over texel in range");
                                let under = source_pixel(t, target, x, y).expect("over destination");
                                let rgb = |v: u32| [(v >> 16) as u8, (v >> 8) as u8, v as u8];
                                let [r, g, b] = look::over(rgb(src), (src >> 24) as u8, rgb(under));
                                0xff00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
                            }),
                            other => panic!("pipeline {other} is outside the fixture"),
                        }
                    }
                }
                other => panic!("command {other} is outside the fixture"),
            }
            at += len;
        }
    });
}

/// Set each pixel of `rect` within the target and the scissor to `pixel(x, y)`.
fn paint(targets: &mut HashMap<u64, Image>, target: u64, scissor: Option<[i32; 4]>, rect: [i32; 4],
    pixel: impl Fn(&HashMap<u64, Image>, i32, i32) -> u32) {
    let (width, height) = targets.get(&target).map(|i| (i.width, i.height)).expect("draw target");
    let s = scissor.unwrap_or([0, 0, width, height]);
    let r = [rect[0].max(s[0]).max(0), rect[1].max(s[1]).max(0), rect[2].min(s[2]).min(width), rect[3].min(s[3]).min(height)];
    for y in r[1]..r[3] {
        for x in r[0]..r[2] {
            let value = pixel(targets, x, y);
            targets.get_mut(&target).unwrap().px[(y * width + x) as usize] = value;
        }
    }
}

pub mod gpu {
    use abi::Plain;
    pub use gpu_abi as abi;
    pub fn caps() -> (i64, abi::Caps) {
        let mut c = abi::Caps::ZERO;
        c.status = abi::status::ADMITTED;
        (0, c)
    }
    pub fn context_create_for(_: u32) -> Result<u64, i64> {
        Ok(1)
    }
    pub fn context_destroy(_: u64) -> i64 {
        0
    }
    pub fn resource_destroy(handle: u64) -> i64 {
        super::TARGETS.with_borrow_mut(|t| t.remove(&handle));
        0
    }
    pub fn target_create(_: u32, width: u32, height: u32) -> Result<u64, i64> {
        Ok(super::new_target(width, height))
    }
    pub fn scanout_target_create(_: u32, width: u32, height: u32) -> Result<u64, i64> {
        Ok(super::new_target(width, height))
    }
    pub fn submit(_: u64, words: &[u32]) -> (i64, abi::Submit) {
        super::execute(words);
        (0, abi::Submit::ZERO)
    }
    pub fn wait(_: u64, _: u64, _: u64) -> (i64, abi::Wait) {
        let mut w = abi::Wait::ZERO;
        w.status = abi::fence_status::OK;
        (0, w)
    }
    pub fn present(_: u64, _: u64) -> (i64, abi::Present) {
        (0, abi::Present::ZERO)
    }
    pub fn modes() -> (i64, abi::Modes) {
        (0, abi::Modes::ZERO)
    }
    pub fn readback_why(target: u64, rect: [u32; 4], pixels: &mut [u8], stride: u32, _: &mut [u8; abi::record::SIZE]) -> (i64, abi::Readback) {
        assert_eq!(target, 0, "bwm reads the displayed scanout");
        super::TARGETS.with_borrow(|t| {
            let image = t.get(&super::SHOWN.get()).expect("a shown scanout");
            for row in 0..rect[3] {
                for col in 0..rect[2] {
                    let v = image.px[((rect[1] + row) as i32 * image.width + (rect[0] + col) as i32) as usize];
                    let at = (row * stride + col * 4) as usize;
                    pixels[at..at + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        });
        (0, abi::Readback::ZERO)
    }
}
pub mod window {
    use abi::Plain;
    pub use breengel_abi as abi;
    pub fn capture(id: u64, pixels: &mut [u8], tree: Option<&mut [u8]>) -> Result<abi::Capture, super::error::Error> {
        assert!(tree.is_none());
        let (_, width, height) = super::SCENE.with_borrow(|s| s.iter().copied().find(|w| w.0 == id)).expect("captured window");
        let commit = super::commit(id);
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                let at = ((y * width as i32 + x) * 4) as usize;
                pixels[at..at + 4].copy_from_slice(&super::client_pixel(id, commit, x, y).to_le_bytes());
            }
        }
        let mut capture = abi::Capture::ZERO;
        (capture.commit_id, capture.width, capture.height) = (commit, width, height);
        Ok(capture)
    }
    pub fn list(_: &mut [abi::WinInfo]) -> Result<usize, super::error::Error> {
        panic!("no list")
    }
    pub unsafe fn raw_call(op: u32, p: *mut u8, _: usize) -> i64 {
        match op {
            abi::op::COMPOSITE_SNAPSHOT => {
                let s = unsafe { &mut *p.cast::<abi::SceneSnapshot>() };
                let scene = super::SCENE.with_borrow(|s| s.clone());
                if s.window_capacity != 0 {
                    for (n, &(id, width, height)) in scene.iter().enumerate().take(s.window_capacity as usize) {
                        let mut w = abi::SceneWindow::ZERO;
                        (w.id, w.sample, w.commit_id, w.width, w.height) = (id, super::SAMPLE + id, super::commit(id), width, height);
                        unsafe { (s.windows as *mut abi::SceneWindow).add(n).write(w) };
                    }
                    s.snapshot = 1;
                }
                (s.width, s.height) = super::DISPLAY.get();
                s.window_count = scene.len() as u32;
                s.damage_count = 0;
                0
            }
            abi::op::COMPOSITE => {
                let c = unsafe { &mut *p.cast::<abi::Composite>() };
                let stream = unsafe { std::slice::from_raw_parts(c.stream as *const u32, (c.length / 4) as usize) }.to_vec();
                super::execute(&stream);
                super::SHOWN.set(c.target);
                super::STREAM.set(stream);
                super::SERIAL.set(super::SERIAL.get() + 1);
                c.serial = super::SERIAL.get();
                0
            }
            _ => panic!("unexpected window operation {op}"),
        }
    }
}
pub mod surface {
    pub enum Format {
        BGRX,
    }
    pub struct Surface(u64);
    impl Surface {
        pub fn new(_: usize, _: usize, _: Format) -> Result<Self, i64> {
            // The first surface bwm makes is its desktop D, the second its background.
            let made = super::SURFACES.get();
            super::SURFACES.set(made + 1);
            Ok(Self(super::DESKTOP_HANDLE + made % 2))
        }
        pub fn wait(&self) -> Result<(), i64> {
            Ok(())
        }
        pub fn handle(&self) -> u64 {
            self.0
        }
        pub fn read_rect(&self, rect: [usize; 4], pixels: &mut [u8], stride: usize) -> Result<(), i64> {
            // bwm reads D on a worker thread, so this serves D from its pattern alone.
            assert_eq!(self.0, super::DESKTOP_HANDLE, "bwm reads back its desktop");
            for row in 0..rect[3] {
                for col in 0..rect[2] {
                    let v = super::desktop_pixel((rect[0] + col) as i32, (rect[1] + row) as i32);
                    pixels[row * stride + col * 4..][..4].copy_from_slice(&v.to_le_bytes());
                }
            }
            Ok(())
        }
    }
}
