//! Run retained production buffers for the case's 60 + 600 epochs, without a GPU.
extern crate libbreenix as breenix;
extern crate self as libbreenix;
extern crate self as libgfx;
extern crate self as libuitest;

include!("bwm_composition/runtime.rs");
#[allow(dead_code)] // The path-included modules also implement rendering and input policy outside this workload.
#[path = "../../../userspace/programs/src/bwm/compositor.rs"]
mod compositor;
#[allow(dead_code)] // The chrome's colours are drawn elsewhere.
#[path = "../../../userspace/programs/src/bwm/look.rs"]
mod look;
#[allow(dead_code)] // The complete pacing policy is exercised in bwm_latency_pacing.rs.
#[path = "../../../userspace/programs/src/bwm/pace.rs"]
mod pace;
#[allow(dead_code)] // Includes the chrome pipeline catalogue too.
#[path = "../../../userspace/programs/src/bwm/render_requirements.rs"]
mod render_requirements;
mod session {
    pub fn timing(serial: u64) -> Result<super::pace::Timing, String> {
        if super::TIMING_UNAVAILABLE.get() {
            return Err("status read failed".into());
        }
        Ok(super::pace::Timing {
            presented_ns: serial,
            period_ns: 0,
            prepare_ns: 1,
            lead_ns: 0,
        })
    }
}

#[allow(dead_code)]
#[path = "../../../userspace/programs/src/bwm/timing.rs"]
mod timing;
#[allow(dead_code)] // Other queue operations are exercised in bwm_validation.rs.
#[path = "../../../userspace/programs/src/bwm/chrome/validation.rs"]
mod validation;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};

thread_local! {
    static EPOCH: Cell<usize> = const { Cell::new(0) };
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static COUNT_LARGE: Cell<bool> = const { Cell::new(false) };
    // Fixed per-thread storage keeps the observer from allocating or mixing parallel cases.
    static LIVE: RefCell<[(usize, usize, usize); 4096]> = const { RefCell::new([(0, 0, 0); 4096]) };
    static MIXED_SIZES: Cell<bool> = const { Cell::new(false) };
    static TIMING_UNAVAILABLE: Cell<bool> = const { Cell::new(false) };
    static CLOCK: Cell<u128> = const { Cell::new(0) };
    static LAST_COMPOSITE: Cell<(u64, [u32; 4])> = const { Cell::new((0, [0; 4])) };
    static LARGE_ALLOCS: Cell<usize> = const { Cell::new(0) };
    static CAPTURES: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}
const SMALL_CAPTURE_SIZE: usize = 240 * 160 * 4;
struct Observe;
unsafe impl GlobalAlloc for Observe {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() && COUNT_LARGE.get() && layout.size() >= SMALL_CAPTURE_SIZE {
            LARGE_ALLOCS.set(LARGE_ALLOCS.get() + 1);
        }
        if !p.is_null() && TRACK.get() {
            LIVE.with_borrow_mut(|live| {
                let slot = live.iter_mut().find(|s| s.0 == 0).expect("observer slots");
                *slot = (p as usize, layout.size(), EPOCH.get());
            });
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let _ = LIVE.try_with(|live| {
            if let Some(slot) = live.borrow_mut().iter_mut().find(|s| s.0 == p as usize) {
                *slot = (0, 0, 0);
            }
        });
        unsafe {
            System.dealloc(p, layout);
        }
    }
}
#[global_allocator]
static ALLOCATOR: Observe = Observe;

fn retained_capacity_after_warmup() -> usize {
    LIVE.with_borrow(|live| live.iter().filter(|s| s.2 > 60).map(|s| s.1).sum())
}
fn epochs(mut step: impl FnMut(usize)) {
    let mut replacement_capacity = 0;
    for epoch in 1..=660 {
        EPOCH.set(epoch);
        TRACK.set(true);
        step(epoch);
        TRACK.set(false);
        if epoch > 60 {
            replacement_capacity += retained_capacity_after_warmup();
        }
    }
    assert_eq!(
        replacement_capacity, 0,
        "retained capacity was allocated after epoch 60"
    );
}

#[test]
fn the_run_takes_the_look_its_build_was_given() {
    // This crate's tests run in a Linux image. scripts/gui-style-guard.sh sets BREENIX_LOOK for
    // the build and the run; an image that drops it would test the product's look instead.
    let built = option_env!("BREENIX_LOOK").and_then(look::Look::named).unwrap_or(&look::Look::CURRENT); // look-guard:ok: the default an unset BREENIX_LOOK means
    assert_eq!(look::active().name, built.name, "the run's look is not the build's");
}

#[test]
fn memory_bound_sampled_eight_window_frames_reuse_retained_capacity() {
    let mut gpu = compositor::Compositor::open_during(800, 600, 36, 1, || ()).0.unwrap_or_else(|e| panic!("{e}"));
    let layers: Vec<_> = (1..=8)
        .map(|id| compositor::Layer {
            window_id: id,
            frame: None,
            content: [0, 0, 32, 32],
        })
        .collect();
    epochs(|epoch| {
        gpu.compose(&layers, None, &[[0, 0, 800, 600]])
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(gpu.last_serial, epoch as u64);
    });
}

#[test]
fn memory_bound_latest_validation_scene_reuses_eight_layers() {
    let mut queue = validation::ValidationQueue::new();
    let mut scene: Vec<_> = (0..8).map(|id| [id, 0, 32, 32]).collect();
    epochs(|epoch| {
        for rect in &mut scene {
            rect[1] = epoch as i32;
        }
        scene = queue.presented(std::mem::take(&mut scene));
        assert_eq!(queue.scene().unwrap()[7], [7, epoch as i32, 32, 32]);
    });
}

#[test]
fn memory_bound_removed_pointer_devices_do_not_accumulate_click_history() {
    let mut clicks = timing::Clicks::new();
    epochs(|epoch| {
        // Eight windows and successive short-lived pointer devices. Each
        // release keeps its press count, then the input batch retires the devices.
        for window in 1..=8 {
            let device = (epoch * 8 + window) as u32;
            assert_eq!(
                clicks.press(
                    device,
                    0x110,
                    window as u64,
                    (0, 0),
                    epoch as u64 * 500_000_000
                ),
                1
            );
            assert_eq!(clicks.release(device, 0x110), 1);
        }
        clicks.retain_devices(|_| false);
    });
}

#[test]
fn completed_frames_advance_when_the_timing_read_fails() {
    TIMING_UNAVAILABLE.set(true);
    let mut gpu = compositor::Compositor::open_during(800, 600, 36, 1, || ()).0.unwrap();
    let layers = [layer(1)];
    EPOCH.set(42);
    gpu.compose(&layers, None, &[[0, 0, 1, 1]])
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(gpu.last_serial, 42);
    assert_eq!(gpu.sampled_commit(1), Some(42));
    assert_eq!(gpu.last_timing.presented_ns, 0);
    assert_eq!(gpu.last_timing.prepare_ns, 10);
    let (first_target, first_damage) = LAST_COMPOSITE.get();
    assert_eq!(first_damage, [0, 0, 800, 600]);

    EPOCH.set(43);
    gpu.compose(&layers, None, &[[0, 0, 1, 1]])
        .unwrap_or_else(|e| panic!("{e}"));
    let (next_target, next_damage) = LAST_COMPOSITE.get();
    assert_ne!(
        first_target, next_target,
        "the completed composite must flip scanout"
    );
    assert_eq!(
        next_damage,
        [0, 0, 1, 1],
        "later frames use only their damage"
    );
    assert_eq!(gpu.last_serial, 43);
    assert_eq!(gpu.sampled_commit(1), Some(43));
}

fn layer(id: u64) -> compositor::Layer {
    let (width, height) = dimensions(id);
    compositor::Layer {
        window_id: id,
        frame: None,
        content: [0, 0, width as i32, height as i32],
    }
}

#[test]
fn scene_admission_reserves_mixed_capture_sizes_before_validation() {
    MIXED_SIZES.set(true);
    let mut gpu = compositor::Compositor::open_during(800, 600, 36, 1, || ()).0.unwrap();
    let layers: Vec<_> = (1..=8).map(layer).collect();
    assert_eq!(gpu.validation_delay_ms(), 0);
    EPOCH.set(1);
    COUNT_LARGE.set(true);
    for _ in 0..1000 {
        gpu.compose(&layers, None, &[[0, 0, 1, 1]])
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            LARGE_ALLOCS.get(),
            8,
            "admission must allocate one buffer per client and reuse it"
        );
    }
    let result = gpu.check_area(1, &layers, None, [0, 0, 1, 1], false);
    COUNT_LARGE.set(false);
    match result {
        Ok((pixels, None)) => assert_eq!(pixels, 1),
        _ => panic!("the mixed-size capture did not finish its one-pixel comparison"),
    }
    assert_eq!(
        LARGE_ALLOCS.get(),
        8,
        "mixed-size capture must reuse the reservations in capture order"
    );
    CAPTURES.with(|seen| assert_eq!(seen.borrow().as_slice(), [1, 2, 3, 4, 5, 6, 7, 8]));
}
