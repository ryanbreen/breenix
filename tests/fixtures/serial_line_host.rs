// Stand in for the privileged UART and the scheduler; include the ARM queue unchanged.
#![allow(dead_code)] // Production APIs unrelated to the TX queue.
extern crate self as log;
extern crate self as spin;

use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex as StdMutex, MutexGuard,
};

#[derive(Clone, Copy)]
pub enum Level {
    Info,
    Warn,
    Debug,
    Trace,
}
/// The kernel log level, as `log::max_level` gives it (Info as the kernel sets it).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LevelFilter {
    Info = 3,
    Debug = 4,
}
pub static MAX_LEVEL: AtomicUsize = AtomicUsize::new(LevelFilter::Info as usize);
pub fn max_level() -> LevelFilter {
    if MAX_LEVEL.load(Ordering::Relaxed) == LevelFilter::Debug as usize {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    }
}
pub struct Mutex<T>(StdMutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self(StdMutex::new(value))
    }
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}
#[macro_export]
macro_rules! serial_println {
    ($($arg:tt)*) => { panic!($($arg)*) };
}

#[path = "../../kernel/src/serial_line.rs"]
mod serial_line;

pub static IRQ_ENABLED: AtomicBool = AtomicBool::new(false);
pub fn arch_interrupts_enabled() -> bool {
    IRQ_ENABLED.load(Ordering::Relaxed)
}
fn arch_halt_while_blocked() {
    unreachable!()
}

mod serial_writer {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Writer {
        Kernel,
        Tty,
    }
    pub fn drain_terminal() {}
}
mod uart_owner {
    use super::*;
    use crate::{serial_line::Uart, serial_writer::Writer};
    use std::sync::mpsc::{Receiver, Sender};
    use std::time::Duration;

    pub enum Kind {
        Plain,
        Record,
        Line,
    }
    pub trait Port {
        fn mask_interrupts() -> u64;
        fn restore_interrupts(saved: u64);
    }
    impl Port for Uart {
        fn mask_interrupts() -> u64 {
            0
        }
        fn restore_interrupts(_: u64) {}
    }
    pub static UART: StdMutex<()> = StdMutex::new(());
    pub static WIRE: StdMutex<Vec<u8>> = StdMutex::new(Vec::new());
    pub static ATTEMPT: StdMutex<Option<Sender<()>>> = StdMutex::new(None);
    pub static STALLED: StdMutex<Option<Sender<()>>> = StdMutex::new(None);
    pub static RESUME: StdMutex<Option<Receiver<()>>> = StdMutex::new(None);
    pub static SKIP: AtomicBool = AtomicBool::new(false);
    pub static ORDERED: AtomicUsize = AtomicUsize::new(0);
    /// Another CPU owns the UART (production: its ticket is being served).
    /// `acquire` and `acquire_ordered` would wait for it; `try_acquire` refuses.
    pub static UART_HELD: AtomicBool = AtomicBool::new(false);
    /// Acquisitions that would have waited for another CPU's ownership.
    pub static BLOCKED: AtomicUsize = AtomicUsize::new(0);
    /// Another CPU is inside the log capture rings (production: `State::capturing`
    /// held by a stalled, skipped owner): capture refuses, as `capturing` does.
    pub static CAPTURE_BUSY: AtomicBool = AtomicBool::new(false);
    /// Stall the next census write before its first byte, as a descheduled
    /// owner would, until resumed.
    pub static CENSUS_STALL: StdMutex<Option<(Sender<()>, Receiver<()>)>> = StdMutex::new(None);

    pub struct Ownership<P>(
        Option<MutexGuard<'static, ()>>,
        core::marker::PhantomData<P>,
        /// As `uart_owner::Ownership::capture_debug` sets it.
        bool,
    );
    impl<P> Ownership<P> {
        pub fn capture_debug(&mut self, debug: bool) {
            self.2 = debug;
        }
        pub fn acquire() -> Self {
            if UART_HELD.load(Ordering::Relaxed) {
                BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            Self(None, core::marker::PhantomData, false)
        }
        pub fn try_acquire() -> Option<Self> {
            (!UART_HELD.load(Ordering::Relaxed)).then(|| Self(None, core::marker::PhantomData, false))
        }
        pub fn acquire_ordered() -> Self {
            if UART_HELD.load(Ordering::Relaxed) {
                BLOCKED.fetch_add(1, Ordering::Relaxed);
            }
            ORDERED.fetch_add(1, Ordering::Relaxed);
            if let Some(tx) = ATTEMPT.lock().unwrap().take() {
                tx.send(()).unwrap();
            }
            let owner = (!SKIP.load(Ordering::Relaxed)).then(|| UART.lock().unwrap());
            Self(owner, core::marker::PhantomData, false)
        }
    }
    /// The kernel log (`/proc/kmsg`): what capture alone put there.
    pub static CAPTURED: StdMutex<String> = StdMutex::new(String::new());
    /// The kernel log view (`/proc/kmsg-sequence`, blogd's source): the
    /// captures and the records written with TEE, less the debug records.
    pub static VIEW: StdMutex<String> = StdMutex::new(String::new());
    fn view(bytes: &[u8], debug: bool) {
        if !debug {
            VIEW.lock().unwrap().push_str(std::str::from_utf8(bytes).unwrap());
        }
    }
    /// As `uart_owner::capture_only`: own the UART, then capture the whole
    /// record unless the capture exclusion is busy, which drops it.
    pub fn capture_only<P>(args: core::fmt::Arguments, debug: bool) -> bool {
        let _ownership = Ownership::<P>::acquire();
        if CAPTURE_BUSY.load(Ordering::Relaxed) {
            return false;
        }
        let text = args.to_string();
        CAPTURED.lock().unwrap().push_str(&text);
        view(text.as_bytes(), debug);
        true
    }
    /// As `uart_owner::capture_owned`: capture the whole record under the
    /// caller's ownership unless the capture exclusion is busy, which refuses it.
    pub fn capture_owned<P>(bytes: &[u8], ownership: &Ownership<P>) -> bool {
        if CAPTURE_BUSY.load(Ordering::Relaxed) {
            return false;
        }
        CAPTURED.lock().unwrap().push_str(std::str::from_utf8(bytes).unwrap());
        view(bytes, ownership.2);
        true
    }
    pub fn write<P, const TEE: bool>(_: Writer, bytes: &[u8], _: Kind, ownership: &mut Ownership<P>) {
        if TEE {
            view(bytes, ownership.2);
        }
        if bytes.starts_with(b"[TTBR0_ASID_CENSUS") {
            let stall = CENSUS_STALL.lock().unwrap().take();
            if let Some((stalled, resume)) = stall {
                stalled.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        }
        for &byte in bytes {
            WIRE.lock().unwrap().push(byte);
            if bytes == b"\r\n" && byte == b'\r' {
                STALLED.lock().unwrap().take().unwrap().send(()).unwrap();
                RESUME
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
        }
    }
}
mod arch_impl {
    pub mod aarch64 {
        pub mod ttbr0 {
            use std::sync::atomic::{AtomicU64, Ordering};
            /// The census's `tagged` counter, which the cases move between marks.
            pub static TAGGED: AtomicU64 = AtomicU64::new(0);
            pub fn compose_asid_census(out: &mut [u8]) -> usize {
                let line = format!(
                    "[TTBR0_ASID_CENSUS:untagged=0:tagged={}:kernel=0:cleared=0]\n",
                    TAGGED.load(Ordering::Relaxed)
                );
                out[..line.len()].copy_from_slice(line.as_bytes());
                line.len()
            }
        }
    }
}
mod per_cpu {
    pub fn is_initialized() -> bool {
        true
    }
    pub fn in_irq_context() -> bool {
        false
    }
}
mod output_accounting {
    pub fn count(_: usize, _: bool) {}
}
/// The kernel's tick count, which the cases move by hand.
mod time {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub static TICKS: AtomicU64 = AtomicU64::new(1_000);
    pub fn get_ticks() -> u64 {
        TICKS.load(Ordering::Relaxed)
    }
}
mod tracing {
    pub mod providers {
        pub mod output {
            pub fn count_unattributed(_: u64) {}
        }
    }
}
mod console {
    pub fn log_bytes_at(_: super::Level, _: &[u8]) {}
}
mod log_notice {
    pub fn pending() -> bool {
        false
    }
    pub fn take(_: impl FnMut(&[u8])) {
        unreachable!()
    }
}
mod task {
    pub mod scheduler {
        pub struct Scheduler;
        impl Scheduler {
            pub fn block_current_for_io_with_timeout(&mut self, _: Option<u64>) {
                unreachable!()
            }
            pub fn unblock(&mut self, _: u64) {
                unreachable!()
            }
        }
        pub fn current_thread_id() -> Option<u64> {
            unreachable!()
        }
        pub fn wake_thread_any_context(_: u64) {}
        pub fn with_scheduler(_: impl FnOnce(&mut Scheduler)) {
            unreachable!()
        }
        pub fn yield_current() {
            std::thread::yield_now();
        }
    }
    pub mod kthread {
        pub fn kthread_run(_: fn(), _: &str) -> Result<(), &'static str> {
            unreachable!()
        }
    }
}
