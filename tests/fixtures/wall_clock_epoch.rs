//! Run the x86 time façade with deterministic CMOS and counter inputs.
extern crate self as log;
extern crate self as spin;
extern crate self as x86_64;

use std::cell::Cell;

const CALIBRATION_EDGE: u64 = 50_000;
thread_local! {
    static NOW: Cell<u64> = const { Cell::new(CALIBRATION_EDGE) };
    static COUNTER_READABLE: Cell<bool> = const { Cell::new(true) };
    static CMOS_INDEX: Cell<u8> = const { Cell::new(0) };
}

macro_rules! clock_log {
    ($($args:tt)*) => { let _ = format_args!($($args)*); };
}
pub(crate) use clock_log as error;
pub(crate) use clock_log as info;
pub(crate) use clock_log as serial_println;

pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}

pub struct Once<T>(std::sync::OnceLock<T>);
impl<T> Once<T> {
    pub const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    pub fn call_once(&self, init: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(init)
    }
}

pub mod instructions {
    pub mod port {
        pub struct Port<T>(u16, std::marker::PhantomData<T>);
        impl Port<u8> {
            pub const fn new(port: u16) -> Self {
                Self(port, std::marker::PhantomData)
            }
            pub unsafe fn read(&mut self) -> u8 {
                assert_eq!(self.0, 0x71);
                match crate::CMOS_INDEX.get() {
                    0x00 => 19,
                    0x02 => 17,
                    0x04 => 7,
                    0x07 => 20,
                    0x08 => 11,
                    0x09 => 26,
                    0x0a => 0,    // No update in progress.
                    0x0b => 0x06, // Binary, 24-hour clock.
                    slot => panic!("unexpected CMOS register {slot:#x}"),
                }
            }
            pub unsafe fn write(&mut self, value: u8) {
                assert_eq!(self.0, 0x70);
                crate::CMOS_INDEX.set(value);
            }
        }
    }
}

pub mod arch_impl {
    pub trait TimerOps {
        fn request_wakeup(deadline: u64) -> bool;
    }
    pub use x86_64 as current;
    pub mod x86_64 {
        pub struct Timer;
        impl super::TimerOps for Timer {
            fn request_wakeup(_: u64) -> bool {
                unreachable!("no wake requests")
            }
        }
        pub mod apic {
            pub fn active() -> bool {
                true
            }
            pub fn calibrate_timer(hz: u32) -> u32 {
                assert_eq!(hz, 200);
                1
            }
            pub fn timer_state() -> (u32, u32, u32) {
                unreachable!("no APIC validation")
            }
        }
        pub mod timer {
            pub fn nanoseconds_at_tsc(sample: u64) -> Option<u64> {
                Some(sample - crate::CALIBRATION_EDGE)
            }
            pub fn rdtsc() -> u64 {
                assert!(
                    crate::COUNTER_READABLE.get(),
                    "coarse clock read the counter"
                );
                crate::NOW.get()
            }
            pub fn rdtsc_serialized() -> u64 {
                rdtsc()
            }
            pub fn frequency_hz() -> u64 {
                1_000_000_000
            }
            pub fn is_calibrated() -> bool {
                true
            }
            pub fn calibrate() {
                unreachable!("the boot clock was already calibrated")
            }
            /// The counter's rate is right from the start.
            pub fn correct_rate() {}
            pub fn nanoseconds_since_base() -> Option<u64> {
                nanoseconds_at_tsc(rdtsc())
            }
            pub fn monotonic_time() -> Option<(u64, u64)> {
                let elapsed = nanoseconds_since_base()?;
                Some((elapsed / frequency_hz(), elapsed % frequency_hz()))
            }
            pub fn user_clock_calibration() -> Option<(u64, u64)> {
                unreachable!("this fixture maps no user clock")
            }
        }
    }
}

// The façade also builds its user clock. Refuse the frame allocation so
// the fixture maps no page.
pub struct VirtAddr;
impl VirtAddr {
    pub fn new(_: u64) -> Self {
        unreachable!()
    }
    pub fn as_u64(&self) -> u64 {
        unreachable!()
    }
    pub fn as_mut_ptr<T>(&self) -> *mut T {
        unreachable!()
    }
}
impl std::ops::Add<u64> for VirtAddr {
    type Output = Self;
    fn add(self, _: u64) -> Self {
        unreachable!()
    }
}
pub mod structures {
    pub mod paging {
        pub struct Page;
        impl Page {
            pub fn containing_address(_: crate::VirtAddr) -> Self {
                unreachable!()
            }
        }
        #[derive(Clone, Copy)]
        pub struct PhysFrame;
        impl PhysFrame {
            pub fn start_address(&self) -> crate::VirtAddr {
                unreachable!()
            }
        }
        pub struct PageTableFlags;
        impl PageTableFlags {
            pub const PRESENT: Self = Self;
            pub const USER_ACCESSIBLE: Self = Self;
            pub const NO_EXECUTE: Self = Self;
        }
        impl std::ops::BitOr for PageTableFlags {
            type Output = Self;
            fn bitor(self, _: Self) -> Self {
                unreachable!()
            }
        }
    }
}
pub mod memory {
    pub fn physical_memory_offset() -> crate::VirtAddr {
        unreachable!()
    }
    pub mod layout {
        pub const MMAP_REGION_END: u64 = 0x10000;
        pub const USER_STACK_REGION_START: u64 = 0x20000;
        pub const MAX_USER_STACK_SIZE: u64 = 0x8000;
    }
    pub mod frame_allocator {
        use crate::structures::paging::PhysFrame;
        pub fn allocate_frame() -> Option<PhysFrame> {
            None
        }
        pub fn deallocate_frame(_: PhysFrame) {
            unreachable!()
        }
        pub fn register_external_leaf_frame(_: PhysFrame) -> Result<(), ()> {
            unreachable!()
        }
    }
    pub mod process_memory {
        use crate::structures::paging::{Page, PageTableFlags, PhysFrame};
        pub struct ProcessPageTable;
        impl ProcessPageTable {
            pub fn map_page(
                &mut self,
                _: Page,
                _: PhysFrame,
                _: PageTableFlags,
            ) -> Result<(), &'static str> {
                unreachable!()
            }
        }
    }
}

pub mod sync {
    pub use crate::Mutex as IrqSpinLock;
    pub use crate::Mutex as SleepLock;
}
#[path = "first_use.rs"]
pub mod first_use;
// The leap second service. The first start of its thread fails.
pub mod task {
    pub use crate::first_use;
    pub mod kthread {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        pub static STARTS: AtomicU32 = AtomicU32::new(0);
        pub static WAKES: AtomicU32 = AtomicU32::new(0);
        #[derive(Clone)]
        pub struct KthreadHandle;
        pub fn service(_: fn(), _: &str) -> Result<KthreadHandle, ()> {
            if STARTS.fetch_add(1, Relaxed) == 0 { Err(()) } else { Ok(KthreadHandle) }
        }
        pub fn kthread_unpark(_: &KthreadHandle) {
            WAKES.fetch_add(1, Relaxed);
        }
        pub fn kthread_park_if(_: impl FnOnce() -> bool) {
            unreachable!()
        }
    }
}
pub mod drivers {
    pub mod watchdog_round {
        pub fn wait(_: u64) -> Result<(), &'static str> {
            unreachable!()
        }
    }
}
pub mod syscall {
    pub mod errno {
        pub const ENOMEM: i32 = 12;
    }
    pub mod sleep {
        pub fn realtime_changed() {
            unreachable!()
        }
    }
}

pub mod interrupts {
    pub fn validate_pic_irq0_unmasked() -> (bool, bool) {
        unreachable!("no PIC validation")
    }
}
pub fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T {
    f()
}

#[path = "../../kernel/src/time/mod.rs"]
#[allow(dead_code, unused_imports)] // The façade exports unrelated timer and mapping APIs.
mod time;

/// ADJ_STATUS with STA_INS and ADJ_SETOFFSET in one call. Without memory for the
/// thread it is refused whole, so that the caller can make the call again.
fn leap_second_without_a_thread() {
    use std::sync::atomic::Ordering::Relaxed;
    use task::kthread::{STARTS, WAKES};
    let call = || {
        let mut tx = [0i64; 26];
        (tx[0], tx[5], tx[9]) = (0x110, 0x10, 5);
        time::adjtimex(&mut tx, true)
    };
    let before = time::current_unix_time();
    assert_eq!(call(), Err(12));
    assert_eq!(time::current_unix_time(), before, "a refused call moved the clock");
    let mut tx = [0i64; 26];
    time::adjtimex(&mut tx, false).unwrap();
    assert_eq!(tx[5] & 0x10, 0, "a refused call set the status");
    for calls in 1..=2 {
        assert!(call().is_ok());
        assert_eq!(time::current_unix_time(), before + 5 * calls);
        assert_eq!((STARTS.load(Relaxed), WAKES.load(Relaxed)), (2, calls as u32));
    }
}

fn main() {
    NOW.set(CALIBRATION_EDGE + 1_407_000_000);
    time::init();
    assert_eq!(time::rtc::get_boot_wall_time(), 1_795_159_039);
    assert_eq!(
        time::get_real_time_ns(),
        (1_795_159_039, 500_000_000),
        "the time before the RTC was read must not count twice"
    );
    let created = time::current_unix_time();
    NOW.set(NOW.get() + 1_100_000_000);
    time::timer_interrupt();
    assert_eq!(
        time::get_monotonic_time(),
        1_100,
        "scheduler timer keeps its own epoch"
    );
    let now = time::current_unix_time();
    COUNTER_READABLE.set(false);
    let read = time::current_unix_time_coarse();
    assert!(
        read > created,
        "read stamp {read} did not advance creation stamp {created}"
    );
    assert_eq!(
        read, now,
        "coarse and precise wall time must share the calibration epoch"
    );
    COUNTER_READABLE.set(true);
    leap_second_without_a_thread();
    // ADJ_TAI, whose value goes in `constant`.
    let mut tx = [0i64; 26];
    (tx[0], tx[6]) = (0x80, 37);
    time::adjtimex(&mut tx, true).unwrap();
    let (seconds, nanos) = time::get_real_time_ns();
    assert_eq!(time::get_tai_ns(), (seconds + 37, nanos));
}
