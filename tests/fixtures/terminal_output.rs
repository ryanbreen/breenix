// The test driver fills each @ site from the worktree before compilation. The terminals,
// their screens, and the wait queues are each test thread's own.
#![allow(dead_code)]
#![feature(allocator_api)]
extern crate alloc;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use tty::{ctty::TtyRef, driver, revoke, vt_ioctl};

thread_local! {
    static FOREGROUND: Cell<usize> = const { Cell::new(1) };
    static TERMINALS: RefCell<BTreeMap<usize, Arc<driver::TtyDevice>>> = RefCell::default();
    static SCREENS: RefCell<BTreeMap<usize, String>> = RefCell::default();
    /// What another CPU does while a write sleeps.
    static MEANWHILE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    /// What another CPU does once these bytes are on a screen.
    static AFTER: RefCell<Option<(&'static str, Box<dyn FnOnce()>)>> = const { RefCell::new(None) };
    static MANAGER_HELD: Cell<bool> = const { Cell::new(false) };
    /// The lock that each terminal's writer takes, with preemption off.
    static EXCLUSIVE: Cell<bool> = const { Cell::new(false) };
    /// A signal for the thread that writes.
    static SIGNAL: Cell<bool> = const { Cell::new(false) };
    static ONLCR: Cell<bool> = const { Cell::new(false) };
}

fn meanwhile() {
    assert!(!EXCLUSIVE.get(), "a write waits with the lock of the other writers held");
    let other = MEANWHILE.take().expect("the write would wait forever");
    other();
}
fn arch_without_interrupts<R>(run: impl FnOnce() -> R) -> R { run() }

mod per_cpu { pub fn in_irq_context() -> bool { false } }
mod serial_writer {
    pub fn exclusive<R>(run: impl FnOnce() -> R) -> R {
        assert!(!crate::EXCLUSIVE.replace(true), "the lock is taken twice");
        let result = run();
        crate::EXCLUSIVE.set(false);
        result
    }
    pub fn terminal_echo(run: impl FnOnce()) -> bool { run(); true }
}
mod serial {
    pub fn set_output_stopped(_: bool) {}
    pub fn sync_log_to_console() {}
}
mod sync {
    pub struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
mod task {
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(1) } }
    pub mod thread { pub enum ThreadState { BlockedOnIO } }
    pub mod waitqueue {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        #[derive(PartialEq)]
        pub enum PrepareOutcome { Queued, Mismatch }
        #[derive(Default)]
        pub struct WaitQueue { waiting: AtomicBool, wakes: AtomicUsize }
        impl WaitQueue {
            pub const fn new() -> Self { Self { waiting: AtomicBool::new(false), wakes: AtomicUsize::new(0) } }
            pub fn is_waited_on(&self) -> bool { self.waiting.load(SeqCst) }
            pub fn wakes(&self) -> usize { self.wakes.load(SeqCst) }
            pub fn notify_all_deferred(&self) {
                self.waiting.store(false, SeqCst);
                self.wakes.fetch_add(1, SeqCst);
            }
            pub fn notify_all(&self) {
                assert!(!crate::MANAGER_HELD.get(), "a wake takes the scheduler's lock with the process manager held");
                self.notify_all_deferred();
            }
            pub fn begin_wait_if(&self, _: super::thread::ThreadState, _: Option<u64>, wait: impl FnOnce() -> bool) -> PrepareOutcome {
                if !wait() { return PrepareOutcome::Mismatch; }
                self.waiting.store(true, SeqCst);
                PrepareOutcome::Queued
            }
        }
    }
}
mod syscall {
    pub mod errno {
        pub const ESRCH: i32 = 3;
        pub const EINTR: i32 = 4;
        pub const EIO: i32 = 5;
        pub const ENXIO: i32 = 6;
        pub const EBADF: i32 = 9;
        pub const EAGAIN: i32 = 11;
        pub const EPERM: i32 = 1;
        pub const EBUSY: i32 = 16;
        pub const ENOTTY: i32 = 25;
    }
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult { Ok(u64), Err(u64) }
    pub mod blocking_io {
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        pub fn wait_prepared(queue: &WaitQueue, outcome: PrepareOutcome) -> Result<(), i32> {
            if outcome == PrepareOutcome::Queued {
                crate::meanwhile();
                if crate::SIGNAL.take() { return Err(super::errno::EINTR); }
                assert!(!queue.is_waited_on(), "nothing woke the write");
            }
            Ok(())
        }
    }
    pub mod multiplex {
        use crate::{task::waitqueue::WaitQueue, tty::pty::PtyPair};
        pub enum Waiters { Static(&'static WaitQueue), Terminal(std::sync::Arc<PtyPair>, fn(&PtyPair) -> &WaitQueue) }
        impl Waiters {
            pub fn wakes(&self) -> usize {
                match self { Self::Static(queue) => queue.wakes(), Self::Terminal(pair, side) => side(pair).wakes() }
            }
        }
    }
}
mod process {
    use crate::{fs::devfs::DeviceType, ipc::fd::{FdKind, OpenFileDescription}};
    use std::sync::Arc;
    pub mod capability { pub const SYS_ADMIN: u32 = 0; }
    pub mod user_ns { pub enum Over { First } }
    /// One process, whose descriptor N is an open /dev/ttyN, and 100 a pseudo-terminal's slave.
    pub struct Table;
    pub struct Row { pub cred: Table, pub fd_table: Table }
    pub struct Entry { description: Arc<OpenFileDescription>, pub kind: FdKind }
    impl Table {
        pub fn has(&self, _: u32, _: user_ns::Over) -> bool { true }
        pub fn find_process_by_thread(&self, _: u64) -> Option<(u64, Row)> { Some((1, Row { cred: Table, fd_table: Table })) }
        pub fn get_io(&self, fd: i32) -> Option<Entry> {
            let description = crate::ipc::fd::OPEN.with_borrow(Clone::clone)?;
            let kind = if fd == 100 {
                FdKind::PtySlave(crate::tty::pty::PAIR.with(Clone::clone))
            } else {
                FdKind::Device(DeviceType::Vt(fd as u8))
            };
            Some(Entry { description, kind })
        }
    }
    impl Entry {
        pub fn terminal_revoked(&self) -> bool { false }
        pub fn open_description(&self) -> Arc<OpenFileDescription> { self.description.clone() }
        pub fn opened(&self) -> u64 { crate::revoke::now() }
    }
    pub struct Guard(Option<Table>);
    impl std::ops::Deref for Guard { type Target = Option<Table>; fn deref(&self) -> &Option<Table> { &self.0 } }
    impl Drop for Guard { fn drop(&mut self) { crate::MANAGER_HELD.set(false); } }
    pub fn manager() -> Guard {
        assert!(!crate::MANAGER_HELD.replace(true));
        Guard(Some(Table))
    }
}
mod fs {
    pub mod devfs {
        #[derive(Clone, Copy)]
        pub enum DeviceType { Console, Tty0, Vt(u8), Null }
        impl DeviceType {
            @terminal
        }
        pub fn redirect_serial_write(_: &[u8]) {}
    }
}
mod ipc {
    pub mod fd {
        use std::{cell::{Cell, RefCell}, sync::Arc};
        pub struct OpenFileDescription;
        impl Drop for OpenFileDescription {
            fn drop(&mut self) { crate::vt_ioctl::description_closed(self); }
        }
        pub enum FdKind {
            Device(crate::fs::devfs::DeviceType),
            PtyMaster(Arc<crate::tty::pty::PtyPair>),
            PtySlave(Arc<crate::tty::pty::PtyPair>),
        }
        thread_local! {
            pub static OPEN: RefCell<Option<Arc<OpenFileDescription>>> = const { RefCell::new(None) };
            pub static NUMBERED: Cell<u16> = const { Cell::new(0) };
        }
        pub fn vt_open_mask() -> u16 { NUMBERED.get() }
    }
    pub mod stdin {
        use crate::task::waitqueue::WaitQueue;
        pub struct VtInput { pub readers: WaitQueue }
        std::thread_local! {
            static QUEUES: &'static [VtInput; 8] = Box::leak(Box::new(std::array::from_fn(|_| VtInput { readers: WaitQueue::new() })));
        }
        pub static INPUT_READERS: WaitQueue = WaitQueue::new();
        pub fn vt_input(num: usize) -> Option<&'static VtInput> { (num != 0).then(|| &QUEUES.with(|queues| *queues)[num]) }
        @input_queue
    }
}
mod console {
    pub mod kbd { pub fn reset(_: usize) {} }
    pub fn log_console() -> usize { 1 }
    pub fn deliver_queued_replies() {}
    pub fn write_tty(unit: &[u8], _: impl FnMut(&[u8])) { write_vt(1, unit) }
    pub fn write_vt(number: usize, unit: &[u8]) {
        let text = std::str::from_utf8(unit).unwrap();
        crate::SCREENS.with_borrow_mut(|screens| screens.entry(number).or_default().push_str(text));
        if let Some((_, other)) = crate::AFTER.with_borrow_mut(|after| after.take_if(|(sign, _)| text.contains(*sign))) {
            other();
        }
    }
    pub mod vt {
        pub const VT_COUNT: usize = 8;
        pub const LOGIN_COUNT: usize = 6;
        const EBUSY: i32 = 16;
        const EPERM: i32 = 1;
        pub fn foreground() -> usize { crate::FOREGROUND.get() }
        pub fn allocated(number: usize) -> bool { crate::driver::vt(number).is_some() }
        pub fn disallocate(number: usize, open: bool) -> Result<(), i32> {
            if open || foreground() == number { return Err(EBUSY); }
            crate::SCREENS.with_borrow_mut(|screens| screens.remove(&number));
            Ok(())
        }
        @route
    }
}

mod tty {
    pub use driver::TtyDevice;
    #[path = "@kernel/tty/echo_ring.rs"] mod echo_ring;
    #[path = "@kernel/tty/revoke.rs"] pub mod revoke;
    pub mod times { pub fn vt_was_written(_: usize, _: usize) {} }
    pub mod termios {
        #[derive(Clone, Copy)]
        pub struct Termios;
        impl Termios {
            pub fn is_opost(&self) -> bool { true }
            pub fn is_onlcr(&self) -> bool { crate::ONLCR.get() }
        }
    }
    pub mod ctty {
        pub enum TtyRef { Vt(std::sync::Arc<super::driver::TtyDevice>), Pty(std::sync::Arc<super::pty::PtyPair>) }
    }
    pub mod jobctl {
        pub enum JobOp { Write }
        pub fn check(_: &super::ctty::TtyRef, _: JobOp) -> Result<(), i32> { Ok(()) }
    }
    pub mod pty {
        use crate::task::waitqueue::WaitQueue;
        use std::sync::{atomic::{AtomicBool, Ordering}, Mutex};
        struct Mutexed<T>(Mutex<T>);
        impl<T> Mutexed<T> { fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() } }
        struct Ring { taken: String, room: usize }
        impl Ring { fn space(&self) -> usize { self.room } }
        pub struct PtyPair {
            pub slave_readers: WaitQueue, pub slave_writers: WaitQueue,
            slave_to_master: Mutexed<Ring>, stopped: AtomicBool, closed: AtomicBool,
        }
        std::thread_local! {
            /// Its ring has room for four bytes.
            pub static PAIR: std::sync::Arc<PtyPair> = std::sync::Arc::new(PtyPair {
                slave_readers: WaitQueue::new(), slave_writers: WaitQueue::new(),
                slave_to_master: Mutexed(Mutex::new(Ring { taken: String::new(), room: 4 })),
                stopped: AtomicBool::new(false), closed: AtomicBool::new(false),
            });
        }
        impl PtyPair {
            pub fn stop(&self, stopped: bool) {
                self.stopped.store(stopped, Ordering::SeqCst);
                if !stopped { self.slave_writers.notify_all(); }
            }
            /// A read of the master.
            pub fn taken(&self) -> String {
                let mut ring = self.slave_to_master.lock();
                ring.room = 4;
                self.slave_writers.notify_all();
                std::mem::take(&mut ring.taken)
            }
            pub fn close_master(&self) { self.closed.store(true, Ordering::SeqCst); self.slave_writers.notify_all(); }
            fn output_stopped(&self) -> bool { self.stopped.load(Ordering::SeqCst) }
            @pair_ready
            pub fn revoke(&self, _: u64) {}
            pub fn revoked_since(&self, _: u64) -> bool { false }
            pub fn master_closed(&self) -> bool { self.closed.load(Ordering::SeqCst) }
        }
        pub mod io {
            use crate::syscall::{errno::EAGAIN, SyscallResult};
            /// Nonblocking alone.
            pub fn write_slave(pair: &super::PtyPair, bytes: &[u8], nonblocking: bool, _: u64) -> SyscallResult {
                assert!(nonblocking);
                let mut ring = pair.slave_to_master.lock();
                let n = if pair.output_stopped() { 0 } else { bytes.len().min(ring.room) };
                if n == 0 { return SyscallResult::Err(EAGAIN as u64); }
                ring.room -= n;
                ring.taken.push_str(std::str::from_utf8(&bytes[..n]).unwrap());
                SyscallResult::Ok(n as u64)
            }
        }
    }
    pub mod driver {
        use super::termios::Termios;
        use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
        const SERIAL_ATOMIC_OUTPUT_BYTES: usize = 256;
        /// The settings, and the bytes that moved the column.
        #[derive(Default)]
        pub struct Discipline { moved: std::cell::RefCell<Vec<u8>> }
        impl Discipline {
            fn lock(&self) -> &Self { self }
            fn termios(&self) -> &Termios { &Termios }
            fn wrote(&self, bytes: &[u8]) { self.moved.borrow_mut().extend_from_slice(bytes) }
        }
        pub struct TtyDevice {
            num: u32,
            ldisc: Discipline,
            pub(super) screen_writers: crate::task::waitqueue::WaitQueue,
            output_stopped: AtomicBool,
            input_flow_stopped: AtomicBool,
            pending_echo: super::echo_ring::EchoRing,
        }
        fn wake_terminal_worker() {}
        @lines
        impl TtyDevice {
            pub fn new(number: usize) -> Self {
                Self {
                    num: number as u32 - 1, ldisc: Default::default(), screen_writers: Default::default(),
                    output_stopped: AtomicBool::new(false),
                    input_flow_stopped: AtomicBool::new(false), pending_echo: super::echo_ring::EchoRing::new(),
                }
            }
            pub fn vt(&self) -> usize { self.num as usize + 1 }
            fn is_console(&self) -> bool { self.num == 0 }
            pub fn get_session(&self) -> Option<u64> { None }
            pub fn moved(&self) -> String { String::from_utf8(self.ldisc.moved.take()).unwrap() }
            fn emit_echo_sinks(&self, unit: &[u8]) { crate::console::write_vt(self.vt(), unit) }
            fn to_sinks(&self, unit: &[u8]) { crate::console::write_vt(self.vt(), unit) }
            /// Typed with echo.
            pub fn typed(&self, text: &str) { for byte in text.bytes() { self.echo_char(byte, &Termios) } }
            /// ^S and ^Q.
            pub fn typed_flow(&self, stop: bool) { self.input_flow(stop) }
            @device
        }
        pub fn vt(number: usize) -> Option<Arc<TtyDevice>> { crate::TERMINALS.with_borrow(|all| all.get(&number).cloned()) }
        pub fn remove_spare(number: usize) { crate::TERMINALS.with_borrow_mut(|all| all.remove(&number)); }
    }
    pub mod vt_ioctl {
        use crate::{console::vt, fs::devfs::DeviceType, syscall::{errno::*, multiplex::Waiters}};
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        pub static ROUTES: AtomicU64 = AtomicU64::new(0);
        @target
        thread_local! {
            static ROUTE: &'static crate::sync::SpinLock<vt::Redirect<crate::ipc::fd::OpenFileDescription, Target>> =
                Box::leak(Box::new(crate::sync::SpinLock::new(vt::Redirect::new())));
        }
        struct Route;
        static REDIRECT: Route = Route;
        impl Route {
            fn lock(&self) -> std::sync::MutexGuard<'static, vt::Redirect<crate::ipc::fd::OpenFileDescription, Target>> {
                ROUTE.with(|route| *route).lock()
            }
        }
        @redirect
        @write
        const VT_DISALLOCATE: u64 = 0;
        fn caller() -> Result<(), i32> { Ok(()) }
        fn permit(_: &(), _: usize, _: bool) -> Result<(), i32> { Ok(()) }
        pub fn disallocate(arg: u64) -> Result<i32, i32> {
            let vt = 1;
            match VT_DISALLOCATE {
                @disallocate
                _ => unreachable!(),
            }
        }
    }
}

mod output {
    use super::*;
    use fs::devfs::DeviceType::{self, Console, Null, Tty0, Vt};
    use ipc::stdin::input_queue;
    use syscall::{errno::*, SyscallResult};

    fn terminals() {
        TERMINALS.set((1..=8).map(|number| (number, Arc::new(driver::TtyDevice::new(number)))).collect());
        SCREENS.set(BTreeMap::new());
        ONLCR.set(false);
    }
    fn stop(number: usize, stopped: bool) { driver::vt(number).unwrap().set_output_stopped(stopped) }
    fn hang_up(number: usize) { revoke::revoke(&TtyRef::Vt(driver::vt(number).unwrap())) }
    fn screen(number: usize) -> String { SCREENS.with_borrow(|screens| screens.get(&number).cloned().unwrap_or_default()) }
    fn write(device: DeviceType, text: &str) -> SyscallResult { vt_ioctl::write(device, text.as_bytes(), false, revoke::now()) }
    fn failed(errno: i32) -> SyscallResult { SyscallResult::Err(errno as u64) }
    /// New terminals, of which `front` is in front.
    fn afresh(front: usize) {
        terminals();
        FOREGROUND.set(front);
    }
    /// Another CPU stops `number` once `sign` is on a screen.
    fn stop_after(sign: &'static str, number: usize) { AFTER.set(Some((sign, Box::new(move || stop(number, true))))) }
    /// TIOCCONS to terminal `fd`, or to the pseudo-terminal at 100.
    fn redirect(fd: i32) {
        ipc::fd::OPEN.set(Some(Arc::new(ipc::fd::OpenFileDescription)));
        assert_eq!(vt_ioctl::redirect(fd), Ok(0));
    }

    /// A write to /dev/tty0 is to the terminal that is in front as it begins.
    #[test]
    fn a_waiting_write_stays_with_its_terminal() {
        terminals();
        FOREGROUND.set(3);
        stop(3, true);
        MEANWHILE.set(Some(Box::new(|| { FOREGROUND.set(2); hang_up(2); stop(3, false); })));
        assert_eq!(write(Tty0, "for three"), SyscallResult::Ok(9));
        assert_eq!((screen(3).as_str(), screen(2).as_str()), ("for three", ""));
        // The next one is to the terminal in front then.
        assert_eq!(write(Tty0, "for two"), SyscallResult::Ok(7));
        assert_eq!(screen(2), "for two");
    }

    /// /dev/tty0 does not keep a terminal in use, so it can be let go under a write that waits.
    #[test]
    fn a_waiting_write_ends_with_its_terminal() {
        for (number, all, result, shown) in [(7, false, failed(EIO), ""), (8, true, failed(EIO), ""), (6, false, SyscallResult::Ok(4), "late")] {
            terminals();
            FOREGROUND.set(number);
            stop(number, true);
            MEANWHILE.set(Some(Box::new(move || {
                FOREGROUND.set(2);
                assert_eq!(vt_ioctl::disallocate(if all { 0 } else { number as u64 }), Ok(0));
            })));
            assert_eq!(write(Tty0, "late"), result, "tty{number}");
            assert_eq!((screen(number).as_str(), screen(2).as_str()), (shown, ""), "tty{number}");
            assert_eq!(vt_ioctl::disallocate(2), Err(EBUSY));
        }
    }

    /// poll's answer is write's, and each way to resume the output wakes who polls.
    #[test]
    fn poll_agrees_with_write() {
        let agree = |device, writes: bool| {
            assert_eq!(vt_ioctl::output_ready(device), writes);
            let result = vt_ioctl::write(device, b"x", true, revoke::now());
            assert_eq!(result, if writes { SyscallResult::Ok(1) } else { failed(EAGAIN) });
        };
        type Turn = fn(usize);
        let stops: [Turn; 2] = [|number| stop(number, true), |number| driver::vt(number).unwrap().typed_flow(true)];
        let resumes: [(usize, Turn); 4] = [
            (0, |number| stop(number, false)), (1, |number| driver::vt(number).unwrap().typed_flow(false)),
            (0, hang_up), (0, |number| assert_eq!(vt_ioctl::disallocate(number as u64), Ok(0))),
        ];
        for (how, resume) in resumes {
            terminals();
            FOREGROUND.set(5);
            for device in [Vt(4), Vt(5), Tty0, Console] { agree(device, true); }
            stops[how](4);
            agree(Vt(4), false);
            for device in [Vt(5), Tty0, Console] { agree(device, true); }
            let wakes = input_queue(4).wakes();
            resume(4);
            assert!(input_queue(4).wakes() > wakes);
            agree(Vt(4), true);
        }
        assert!(vt_ioctl::output_ready(Null));
    }

    /// TIOCCONS takes the output of /dev/tty0 elsewhere, so its own terminal does not hold it.
    #[test]
    fn redirected_output_does_not_wait_for_its_own_terminal() {
        terminals();
        FOREGROUND.set(3);
        stop(3, true);
        assert!(!vt_ioctl::output_ready(Tty0));
        ipc::fd::OPEN.set(Some(Arc::new(ipc::fd::OpenFileDescription)));
        let wakes = input_queue(3).wakes();
        assert_eq!(vt_ioctl::redirect(4), Ok(0));
        assert!(input_queue(3).wakes() > wakes);
        assert!(vt_ioctl::output_ready(Tty0) && !vt_ioctl::output_ready(Vt(3)));
        assert_eq!(write(Tty0, "elsewhere"), SyscallResult::Ok(9));
        assert_eq!((screen(3).as_str(), screen(4).as_str()), ("", "elsewhere"));
        // Its last close ends the route, and so does the end of the target. Who polls an alias hears.
        hang_up(4);
        assert!(!vt_ioctl::output_ready(Tty0));
        let wakes = input_queue(3).wakes();
        ipc::fd::OPEN.set(None);
        assert!(input_queue(3).wakes() > wakes);
        assert!(!vt_ioctl::output_ready(Tty0));
    }

    /// Echo that a stop held back is shown when the output goes on, and never to the next session.
    #[test]
    fn held_echo_is_not_for_the_next_session() {
        for by_key in [false, true] {
            type Turn = fn(usize);
            let ends: [(bool, Turn); 3] = [
                (true, |_| ()), (false, hang_up), (false, |number| assert_eq!(vt_ioctl::disallocate(number as u64), Ok(0))),
            ];
            for (shown, end) in ends {
                terminals();
                FOREGROUND.set(2);
                let tty = driver::vt(6).unwrap();
                if by_key { tty.typed_flow(true) } else { tty.set_output_stopped(true) }
                tty.typed("secret");
                end(6);
                assert_eq!(screen(6), "");
                tty.typed_flow(false);
                tty.set_output_stopped(false);
                assert_eq!(write(Vt(6), " login:"), SyscallResult::Ok(7));
                assert_eq!(screen(6), if shown { "secret login:" } else { " login:" });
            }
        }
    }

    /// The rest of a write that a stop caught in the middle is not for the next session.
    #[test]
    fn a_write_caught_in_the_middle_ends_with_the_session() {
        let ends: [fn(); 2] = [|| hang_up(7), || { FOREGROUND.set(2); assert_eq!(vt_ioctl::disallocate(7), Ok(0)); }];
        for end in ends {
            afresh(7);
            stop_after("one", 7);
            MEANWHILE.set(Some(Box::new(end)));
            assert_eq!(write(Tty0, "one\ntwo\nthree\n"), failed(EIO));
            assert!(!screen(7).contains("two"), "{}", screen(7));
        }
    }

    /// A write that a stop caught in the middle holds up no other terminal, and goes on
    /// at the byte where it stopped, whether TIOCCONS sent it here or not.
    #[test]
    fn a_write_caught_in_the_middle_lets_others_write() {
        for (redirected, onlcr) in [(false, false), (false, true), (true, false), (true, true)] {
            afresh(1);
            ONLCR.set(onlcr);
            if redirected { redirect(3); }
            stop_after("two", 3);
            MEANWHILE.set(Some(Box::new(|| {
                assert_eq!(driver::vt(3).unwrap().moved(), "one\ntwo\n");
                assert_eq!(write(Vt(1), "meanwhile"), SyscallResult::Ok(9));
                driver::vt(3).unwrap().typed("echo ");
                stop(3, false);
            })));
            let device = if redirected { Console } else { Vt(3) };
            assert_eq!(write(device, "one\ntwo\nthree\n"), SyscallResult::Ok(14));
            let shown = "one\ntwo\necho three\n";
            assert_eq!(screen(3), if onlcr { shown.replace('\n', "\r\n") } else { shown.into() });
            assert_eq!((screen(1).as_str(), driver::vt(3).unwrap().moved().as_str()), ("meanwhile", "three\n"));
            ipc::fd::OPEN.set(None);
        }
    }

    /// A signal or O_NONBLOCK ends such a write with the count of the caller's bytes
    /// that went out, and one that has put nothing out with an error.
    #[test]
    fn a_write_caught_in_the_middle_counts_its_bytes() {
        let long = "x".repeat(600) + "\n";
        for redirected in [false, true] {
            let device = if redirected { Console } else { Vt(3) };
            for nonblocking in [false, true] {
                // A line's end with ONLCR, and the middle of a long line.
                for (text, sign, count) in [("one\ntwo\nthree\n", "two", 8), (long.as_str(), "x", 256)] {
                    afresh(1);
                    ONLCR.set(true);
                    if redirected { redirect(3); }
                    let write = |text: &str| vt_ioctl::write(device, text.as_bytes(), nonblocking, revoke::now());
                    let signal = || if !nonblocking { MEANWHILE.set(Some(Box::new(|| SIGNAL.set(true)))) };
                    stop_after(sign, 3);
                    signal();
                    assert_eq!(write(text), SyscallResult::Ok(count));
                    assert_eq!(screen(3), text[..count as usize].replace('\n', "\r\n"));
                    signal();
                    assert_eq!(write(&text[count as usize..]), failed(if nonblocking { EAGAIN } else { EINTR }));
                    stop(3, false);
                    assert_eq!(write(&text[count as usize..]), SyscallResult::Ok(text.len() as u64 - count));
                    assert_eq!(screen(3), text.replace('\n', "\r\n"));
                    ipc::fd::OPEN.set(None);
                }
            }
        }
    }

    /// With TIOCCONS in force, poll asks the target what the write asks it, and what makes
    /// the target writable again wakes who polls the alias.
    #[test]
    fn poll_of_an_alias_agrees_with_a_redirected_write() {
        let agree = |writes: bool| for device in [Tty0, Console] {
            assert_eq!(vt_ioctl::output_ready(device), writes);
            let result = vt_ioctl::write(device, b"x", true, revoke::now());
            assert_eq!(result, if writes { SyscallResult::Ok(1) } else { failed(EAGAIN) });
        };
        let wakes = || vt_ioctl::redirected_writers(Tty0).unwrap().wakes();
        afresh(2);
        assert!(vt_ioctl::redirected_writers(Tty0).is_none());
        redirect(4);
        agree(true);
        let before = wakes();
        stop(4, true);
        agree(false);
        stop(4, false);
        assert!(wakes() > before);
        agree(true);
        // A revoked target takes no more output: the aliases are their own terminals again.
        stop(4, true);
        let queue = vt_ioctl::redirected_writers(Tty0).unwrap();
        let before = queue.wakes();
        hang_up(4);
        assert!(queue.wakes() > before);
        agree(true);

        ipc::fd::OPEN.set(None);
        redirect(100);
        let pair = tty::pty::PAIR.with(Clone::clone);
        agree(true);
        pair.stop(true);
        agree(false);
        let before = wakes();
        pair.stop(false);
        assert!(wakes() > before);
        agree(true);
        // Four bytes have filled it.
        agree(false);
        let before = wakes();
        assert_eq!(pair.taken(), "xxxx");
        assert!(wakes() > before);
        agree(true);
        stop(2, true);
        pair.close_master();
        assert!(!vt_ioctl::output_ready(Tty0) && vt_ioctl::output_ready(Console));
        assert!(vt_ioctl::redirected_writers(Vt(2)).is_none());
        ipc::fd::OPEN.set(None);
    }
}
