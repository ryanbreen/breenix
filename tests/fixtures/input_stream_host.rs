#![feature(allocator_api)]
extern crate alloc;
extern crate self as libbreenix;

#[path = "../../kernel/src/syscall/plain_data.rs"]
pub mod plain_data;
mod syscall {
    pub use crate::plain_data;
}
pub mod ui_clock {
    pub fn now_ns() -> u64 {
        100
    }
    pub fn configured() -> bool {
        false
    }
}
pub mod errno {
    #[derive(Debug)]
    pub enum Errno {
        EALREADY,
        Other,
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
pub mod input {
    pub use input_abi::*;
    pub struct Reader;
    impl Reader {
        pub fn dispose(&self, disposition: &Disposition) -> Result<(), super::error::Error> {
            super::transport::dispose(disposition).map_err(|error| {
                super::error::Error::Os(if error == 114 {
                    super::errno::Errno::EALREADY
                } else {
                    super::errno::Errno::Other
                })
            })
        }
    }
}
// Click and timeout handling are exercised in separate window-manager tests.
#[allow(dead_code)]
#[path = "../../userspace/programs/src/bwm/timing.rs"]
mod timing;
#[allow(dead_code)]
mod compositor_input {
    use crate::input as core_input;
    use input_abi::{disposition as outcome, kind, reason, Event};
    static READER: std::sync::OnceLock<core_input::Reader> = std::sync::OnceLock::new();
    include!("../../userspace/programs/src/bwm/input_source.rs");

    pub fn initialize() {
        READER.get_or_init(|| core_input::Reader);
    }
}

use std::{alloc::{GlobalAlloc, Layout, System}, cell::Cell};

thread_local! {
    static MASKED: Cell<bool> = const { Cell::new(false) };
    static CHECK_MASK: Cell<bool> = const { Cell::new(false) };
    static REFUSE_GRAB_IDS: Cell<bool> = const { Cell::new(false) };
}

struct InputAllocator;

unsafe impl GlobalAlloc for InputAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout == Layout::array::<u32>(3).unwrap()
            && REFUSE_GRAB_IDS.try_with(Cell::get).unwrap_or(false)
        {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: InputAllocator = InputAllocator;

fn arch_without_interrupts<T>(f: impl FnOnce() -> T) -> T {
    let old = MASKED.replace(true);
    let result = f();
    MASKED.set(old);
    result
}

struct Lock<T>(std::sync::Mutex<T>);
impl<T> Lock<T> {
    const fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        let guard = self.0.lock().unwrap();
        if CHECK_MASK.get() && !MASKED.get() {
            assert!(
                self.0.try_lock().is_ok(),
                "same-CPU syscall spins on preempted registration owner"
            );
        }
        guard
    }
}

#[path = "../../kernel/src/input/event.rs"]
pub mod event;

mod hardware {
    pub const DEVICE_LIMIT: usize = 1024;
    pub struct Description {
        pub capabilities: Vec<input_abi::Capability>,
        pub keyboard: Option<u32>,
    }
    pub struct Device {
        pub id: u32,
        pub keyboard: Option<u32>,
    }
}

mod window {
    use super::Lock;
    use std::{
        collections::BTreeMap,
        sync::atomic::{AtomicUsize, Ordering},
    };

    pub static LOCKS: AtomicUsize = AtomicUsize::new(0);
    pub struct Meta {
        pub rejected: [u64; 8],
        pub rejected_count: u32,
    }
    pub struct Window {
        pub meta: Meta,
    }
    pub struct Caller {
        pub tgid: u64,
    }
    impl Caller {
        pub fn current() -> Result<Self, i32> {
            Ok(Self { tgid: 1 })
        }
    }
    pub struct Claim {
        pub epoch: u64,
    }
    pub struct Registry {
        pub windows: BTreeMap<u64, Window>,
        pub claim: Option<Claim>,
    }
    impl Registry {
        pub fn is_compositor(&self, caller: &Caller) -> bool {
            caller.tgid == 1
        }
    }
    pub struct RegistryLock(Lock<Registry>);
    impl RegistryLock {
        pub fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
            LOCKS.fetch_add(1, Ordering::Relaxed);
            self.0.lock()
        }
    }
    pub static REGISTRY: RegistryLock = RegistryLock(Lock::new(Registry {
        windows: BTreeMap::new(),
        claim: Some(Claim { epoch: 1 }),
    }));

    pub mod events {
        pub fn now_ns() -> u64 {
            1
        }
    }
    pub mod pipeline {
        pub fn record(_: u32, _: u64, _: u64, _: u64) {}
    }
}

mod control {
    use super::Lock;
    pub trait Replay: Sync {}
    static BOUND: Lock<[Option<&'static dyn Replay>; 2]> = Lock::new([None, None]);
    include!("../../kernel/src/input/replay_register.rs");

    struct Driver;
    impl Replay for Driver {}
    static DRIVER: Driver = Driver;

    #[test]
    fn replay_registration_masks_and_restores_caller() {
        super::CHECK_MASK.set(true);
        for (pointer, masked) in [(false, false), (true, true)] {
            super::MASKED.set(masked);
            register(&DRIVER, pointer);
            assert_eq!(super::MASKED.get(), masked);
        }
        super::CHECK_MASK.set(false);
        assert!(BOUND.lock().iter().all(Option::is_some));
    }
}

// Methods not selected in this fixture remain in the kernel's production module.
#[allow(dead_code)]
mod transport {
    use super::{hardware, window, Lock};
    use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
    use core::sync::atomic::Ordering;
    use input_abi::{disposition, kind, reason, syn, Capability, Disposition, Event};
    const ENOMEM: i32 = 12;
    const ENOSPC: i32 = 28;
    const EAGAIN: i32 = 11;
    const MAX_CAPABILITIES: usize = 512;
    const EINVAL: i32 = 22;
    const ENOTTY: i32 = 25;
    const ENODEV: i32 = 19;
    const EFAULT: i32 = 14;
    const EBUSY: i32 = 16;
    const EPERM: i32 = 1;
    const ENOENT: i32 = 2;
    const EIO: i32 = 5;
    const EALREADY: i32 = 114;
    use input_abi::ioctl;
    mod userptr {
        pub fn copy_from_user<T: Copy>(arg: *const T) -> Result<T, u64> {
            Ok(unsafe { *arg })
        }
        pub fn copy_to_user<T: Copy>(arg: *mut T, value: &T) -> Result<(), u64> {
            unsafe {
                *arg = *value;
            }
            Ok(())
        }
    }
    struct InputFile {
        reader: Option<u64>,
        read_gate: Lock<()>,
    }
    fn retire_descriptors() {}
    fn wake_service() {}
    fn wake_readers() {}
    include!("../../kernel/src/input/stream_ioctl.rs");

    pub fn dispose(disposition: &Disposition) -> Result<(), u64> {
        descriptor().ioctl(ioctl::DISPOSITION, std::ptr::from_ref(disposition) as u64)?;
        Ok(())
    }
    fn descriptor() -> InputFile {
        InputFile {
            reader: Some(7),
            read_gate: Lock::new(()),
        }
    }
    struct WaitQueue;
    include!("../../kernel/src/input/stream_state.rs");
    include!("../../kernel/src/input/stream_batch.rs");
    include!("../../kernel/src/input/stream_query.rs");
    include!("../../kernel/src/input/stream_register.rs");

    static STATE: Lock<State> = Lock::new(State::new());

    #[test]
    fn hardware_registration_masks_and_restores_caller() {
        super::CHECK_MASK.set(true);
        for (index, masked) in [false, true].into_iter().enumerate() {
            super::MASKED.set(masked);
            let device = register_hardware(hardware::Description {
                capabilities: Vec::new(),
                keyboard: Some(1),
            })
            .unwrap();
            assert_eq!((device.id as usize, device.keyboard), (index + 1, Some(1)));
            assert_eq!(super::MASKED.get(), masked);
        }
        super::CHECK_MASK.set(false);
    }

    #[test]
    fn lookup_work_and_proc_equivalence() {
        let mut costs = Vec::new();
        for n in [8u64, 8192] {
            {
                let mut s = STATE.lock();
                s.ledger.clear();
                for serial in 100..100 + n {
                    s.ledger.push_back(Row {
                        event: Event {
                            serial,
                            ..Event::default()
                        },
                        reader: None,
                        outcome: Some(Disposition {
                            serial,
                            window: 7,
                            disposition: disposition::DELIVERED,
                            ..Disposition::default()
                        }),
                    });
                }
                s.ledger[1].outcome = None;
            }
            {
                let mut r = window::REGISTRY.lock();
                r.windows.clear();
                r.windows.insert(
                    7,
                    window::Window {
                        meta: window::Meta {
                            rejected: [100 + n - 1, 0, 0, 0, 0, 0, 0, 0],
                            rejected_count: 1,
                        },
                    },
                );
            }
            let snapshot = try_ledger().unwrap();
            for serial in [100, 100 + n - 1, 101, 99, 100 + n] {
                ROW_LOOKUPS.store(0, Ordering::Relaxed);
                window::LOCKS.store(0, Ordering::Relaxed);
                let found = outcome(serial);
                let visits = ROW_LOOKUPS.load(Ordering::Relaxed);
                let locks = window::LOCKS.load(Ordering::Relaxed);
                let line = snapshot
                    .lines()
                    .find(|line| line.split_whitespace().next() == Some(&serial.to_string()));
                match (found, line) {
                    (Some(d), Some(line)) => {
                        let fields: Vec<_> = line.split_whitespace().collect();
                        let expected = if serial == 100 {
                            ("delivered", disposition::DELIVERED)
                        } else {
                            ("client-rejected", disposition::CLIENT_REJECTED)
                        };
                        assert_eq!(fields[1], expected.0);
                        assert_eq!(d.disposition, expected.1);
                        assert_eq!(d.window.to_string(), fields[2]);
                        assert_eq!(d.reason, 0);
                        costs.push((n, visits, locks));
                    }
                    (None, None) => assert!(![100, 100 + n - 1].contains(&serial)),
                    _ => panic!("query differs from proc ledger for {serial}"),
                }
            }
        }
        for (n, visits, locks) in costs {
            assert_eq!((visits, locks), (1, 1), "outcome lookup scales at {n} rows");
        }
    }

    fn grabbed_state() -> State {
        let mut s = State::new();
        s.devices.0.reserve(1);
        s.devices.insert_reserved(
            1,
            Device {
                capabilities: Vec::new(),
                injector_time: false,
                last_time: 0,
                modifiers: 0,
                reserved: 0,
                held: Vec::new(),
            },
        );
        s.readers.0.reserve(1);
        s.readers.insert_reserved(
            7,
            Reader {
                batches: VecDeque::new(),
                events: 0,
                dropped: None,
                wake: Arc::new(WaitQueue),
                revoked: false,
            },
        );
        s.grab = Some(Grab {
            reader: 7,
            devices: Vec::new(),
            holder: 1,
            epoch: 1,
        });
        s
    }

    #[test]
    fn pressure_grab_allocation_refusal_keeps_the_existing_grab() {
        {
            let mut state = STATE.lock();
            *state = grabbed_state();
            state.next_hardware = 2;
        }
        for _ in 0..2 {
            register_hardware(hardware::Description { capabilities: Vec::new(), keyboard: None })
                .unwrap();
        }
        let ids = [1u32, 2, 3];
        let selection = input_abi::Selection {
            devices: ids.as_ptr() as u64,
            count: ids.len() as u32,
            reserved: 0,
        };
        super::REFUSE_GRAB_IDS.set(true);
        let result = descriptor().ioctl(ioctl::GRAB, std::ptr::from_ref(&selection) as u64);
        super::REFUSE_GRAB_IDS.set(false);
        assert_eq!(result, Err(ENOMEM as u64));
        assert!(STATE.lock().grab.as_ref().unwrap().devices.is_empty());
    }

    #[test]
    fn pressure_keeps_console_admission() {
        let mut s = grabbed_state();
        for n in 1..=8192 {
            s.ledger.push_back(Row {
                event: Event {
                    serial: n,
                    device: 1,
                    ..Event::default()
                },
                reader: Some(7),
                outcome: if n == 1 {
                    None
                } else {
                    Some(Disposition::default())
                },
            });
        }
        s.next_serial = 8193;
        assert!(
            s.reserve_ledger(4).is_ok(),
            "unresolved app input blocks console-switch admission"
        );
        assert!(s.ledger.len() + 4 <= 8192);
        assert!(
            s.readers.get(&7).unwrap().dropped.is_some(),
            "custody loss must be reported"
        );
        let records = [29, 56, 59]
            .map(|code| Record {
                event: Event {
                    kind: kind::KEY,
                    code,
                    value: 1,
                    ..Event::default()
                },
                payload: Vec::new(),
            })
            .into_iter()
            .collect();
        let console = s.publish(1, records).unwrap();
        assert!(console.iter().any(|e| e.code == 59 && e.reserved));
    }

    #[test]
    fn pressure_repeats_reach_grab_holder_with_pending_custody() {
        let mut s = grabbed_state();
        s.publish(
            1,
            vec![Record {
                event: Event {
                    kind: kind::KEY,
                    code: 14,
                    value: 2,
                    ..Event::default()
                },
                payload: Vec::new(),
            }],
        )
        .unwrap();
        assert_eq!(
            s.readers
                .get(&7)
                .unwrap()
                .batches
                .front()
                .expect("repeat reached grab holder")
                .records[0]
                .value,
            2
        );
        assert!(
            s.ledger[0].outcome.is_none(),
            "compositor must account for the repeat"
        );
        let serial = s.ledger[0].event.serial;
        *STATE.lock() = s;
        let mut query = Disposition {
            serial,
            ..Disposition::default()
        };
        descriptor()
            .ioctl(ioctl::OUTCOME, std::ptr::from_mut(&mut query) as u64)
            .unwrap();
        assert_eq!(
            query,
            Disposition {
                serial,
                ..Disposition::default()
            }
        );
    }

    #[test]
    fn suppressed_repeat_has_a_terminal_source_row() {
        let event = Event {
            serial: 42,
            device: 7,
            kind: kind::KEY,
            code: 30,
            value: 2,
            ..Event::default()
        };
        {
            let mut s = STATE.lock();
            *s = grabbed_state();
            s.ledger.push_back(Row {
                event,
                reader: Some(7),
                outcome: None,
            });
        }
        assert!(
            try_ledger().unwrap().is_empty(),
            "pending rows must not masquerade as terminal"
        );
        crate::compositor_input::initialize();
        let mut timing = crate::timing::Timing::new();
        timing.key(Event { value: 1, ..event }, Some(9), false, 0);
        crate::compositor_input::begin(event);
        assert!(
            crate::compositor_input::suppress_device_repeat(event, &mut timing, || Some(9)),
            "a device repeat reached ordinary key delivery"
        );
        assert_eq!(try_ledger().unwrap(), "42 wm-handled 0 none\n");
        assert_eq!(STATE.lock().ledger.len(), 1);
        assert!(STATE.lock().derivations.0.is_empty());
        let first = timing.due(500_000_000, Some(9));
        assert_eq!(
            first.len(),
            1,
            "device repeat must not reset the UI deadline"
        );
        assert_eq!((first[0].source.serial, first[0].derived), (42, 2));
    }
}
