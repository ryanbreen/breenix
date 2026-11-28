// Host GPU boundary: deterministic eight-window snapshots, no device execution.

pub mod startup {
    pub fn mark(_: &str) {}
    pub fn at(_: &str, _: u64) {}
}
pub mod ui_clock {
    pub fn configured() -> bool {
        false
    }
}
mod chrome {
    pub(super) fn background_runs(_: usize, _: usize, _: impl FnMut(u32, &[[i32; 4]])) {
        panic!("background painting is outside the composition fixture");
    }
}

fn dimensions(id: u64) -> (u32, u32) {
    if !MIXED_SIZES.get() {
        (32, 32)
    } else if id == 4 {
        (640, 480)
    } else {
        (240, 160)
    }
}

pub mod input {
    pub use breenix::input::{kind, syn, Event};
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
pub mod gpu {
    use abi::Plain;
    pub use gpu_abi as abi;
    pub fn caps() -> (i64, abi::Caps) {
        let mut c = abi::Caps::ZERO;
        c.status = abi::status::ADMITTED;
        (0, c)
    }
    pub fn context_create_for(pipelines: u32) -> Result<u64, i64> {
        assert_eq!(pipelines, super::render_requirements::SCENE_PIPELINES);
        Ok(1)
    }
    pub fn context_destroy(_: u64) -> i64 {
        0
    }
    pub fn resource_destroy(_: u64) -> i64 {
        0
    }
    pub fn target_create(_: u32, _: u32, _: u32) -> Result<u64, i64> {
        Ok(2)
    }
    pub fn scanout_target_create(_: u32, _: u32, _: u32) -> Result<u64, i64> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(3);
        Ok(NEXT.fetch_add(1, Ordering::Relaxed))
    }
    pub fn submit(_: u64, _: &[u32]) -> (i64, abi::Submit) {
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
    pub fn readback_why(
        target: u64,
        rect: [u32; 4],
        pixels: &mut [u8],
        stride: u32,
        _: &mut [u8; abi::record::SIZE],
    ) -> (i64, abi::Readback) {
        assert_eq!(
            (target, rect, pixels.len(), stride),
            (0, [0, 0, 1, 1], 4, 4)
        );
        pixels.fill(0);
        (0, abi::Readback::ZERO)
    }
}
pub mod window {
    use abi::Plain;
    pub use breengel_abi as abi;
    pub fn capture(
        id: u64,
        pixels: &mut [u8],
        tree: Option<&mut [u8]>,
    ) -> Result<abi::Capture, super::error::Error> {
        let (width, height) = super::dimensions(id);
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        assert!(tree.is_none());
        pixels.fill(0);
        super::CAPTURES.with(|seen| seen.borrow_mut().push(id));
        let mut capture = abi::Capture::ZERO;
        capture.commit_id = super::EPOCH.get() as u64;
        capture.width = width;
        capture.height = height;
        Ok(capture)
    }
    pub fn list(_: &mut [abi::WinInfo]) -> Result<usize, super::error::Error> {
        panic!("no list")
    }
    pub unsafe fn raw_call(op: u32, p: *mut u8, _: usize) -> i64 {
        match op {
            abi::op::COMPOSITE_SNAPSHOT => {
                let s = unsafe { &mut *p.cast::<abi::SceneSnapshot>() };
                if s.window_capacity != 0 {
                    assert!(s.window_capacity >= 8);
                    for i in 0..8 {
                        let mut w = abi::SceneWindow::ZERO;
                        w.id = i + 1;
                        w.sample = i + 10;
                        w.commit_id = super::EPOCH.get() as u64;
                        (w.width, w.height) = super::dimensions(w.id);
                        unsafe {
                            (s.windows as *mut abi::SceneWindow)
                                .add(i as usize)
                                .write(w);
                        }
                    }
                    s.snapshot = 1;
                }
                s.width = 800;
                s.height = 600;
                s.window_count = 8;
                s.damage_count = 0;
                0
            }
            abi::op::COMPOSITE => {
                let c = unsafe { &mut *p.cast::<abi::Composite>() };
                c.serial = super::EPOCH.get() as u64;
                let stream = unsafe {
                    std::slice::from_raw_parts(c.stream as *const u32, (c.length / 4) as usize)
                };
                // Both composition checks send one rectangle. BEGIN's four words precede SCISSOR.
                assert_eq!(stream[4], gpu_abi::stream::cmd::SCISSOR);
                super::LAST_COMPOSITE.set((c.target, stream[6..10].try_into().unwrap()));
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
    pub struct Surface;
    impl Surface {
        pub fn new(_: usize, _: usize, _: Format) -> Result<Self, i64> {
            Ok(Self)
        }
        pub fn wait(&self) -> Result<(), i64> {
            Ok(())
        }
        pub fn handle(&self) -> u64 {
            4
        }
        pub fn read_rect(
            &self,
            rect: [usize; 4],
            pixels: &mut [u8],
            stride: usize,
        ) -> Result<(), i64> {
            assert_eq!((rect, pixels.len(), stride), ([0, 0, 1, 1], 4, 4));
            pixels.fill(0);
            Ok(())
        }
    }
}
