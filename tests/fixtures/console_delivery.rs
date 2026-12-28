// The test driver fills each @ site from the worktree before compilation.
#![feature(allocator_api)]
extern crate alloc;
use std::sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU8}};
use std::cell::RefCell;

struct Lock<T>(Mutex<T>);
impl<T> Lock<T> {
    fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
    fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}
struct Wake;
impl Wake { fn notify_all_deferred(&self) {} }
struct Input { readers: Wake }
fn vt_input(_: usize) -> Option<Input> { None }
fn wake_blocked_readers_try() {}
static INPUT_READERS: Wake = Wake;
const STDIN_BUF_SIZE: usize = 4096;
#[path = "@kernel/ipc/stdin_buffer.rs"] mod buffer;
static STDIN_BUFFER: Lock<buffer::StdinBuffer> = Lock(Mutex::new(buffer::StdinBuffer::new()));
@admit

mod random {
    pub enum Event { TtyInput }
    pub fn add_event(_: Event, _: u64) {}
}
mod tty {
    use super::*;
    #[path = "@kernel/tty/line_discipline.rs"] pub mod line_discipline;
    #[path = "@kernel/tty/termios.rs"] pub mod termios;
    #[path = "@kernel/tty/keyboard_input.rs"] mod keyboard_input;
    #[path = "@kernel/tty/input_source.rs"] pub mod input_source;
    pub use input_source::InputSource;
    pub use line_discipline::LineDiscipline;
    mod driver {
        use super::*;
        pub(super) struct Device {
            pub ldisc: Lock<LineDiscipline>,
            pub input_sources: input_source::InputSources,
            pub signals: RefCell<Vec<u32>>,
        }
        impl Device {
            fn echo_char(&self, _: u8, _: &termios::Termios) {}
            fn input_flow(&self, _: bool) {}
            fn transfer_input(&self, _: &mut LineDiscipline) -> bool { false } // backpressure
            fn drain_echo(&self) {}
            fn send_signal_to_foreground_nonblock(&self, s: u32) { self.signals.borrow_mut().push(s) }
            fn wake_blocked_readers_nonblock() {}
            pub(super) @input
        }
    }
    pub fn signal_after_overflow(c: u8) -> Vec<u32> {
        let dev = driver::Device {
            ldisc: Lock(Mutex::new(LineDiscipline::new())),
            input_sources: input_source::InputSources::new(),
            signals: RefCell::default(),
        };
        let mut pending = keyboard_input::PendingInput::new();
        for b in [b'\n'].into_iter().chain(std::iter::repeat_n(b'x', 4100)).chain([c]) {
            assert!(pending.push(b, InputSource::Other));
            pending.drain(|b, src| dev.input_char_source_nonblock(b, src));
        }
        dev.signals.into_inner()
    }
}

#[derive(Debug, PartialEq)]
enum Sink { Serial(Vec<u8>), Screen, Slave, Written(usize, usize) }
thread_local! { static EVENTS: RefCell<Vec<Sink>> = const {RefCell::new(Vec::new())}; }
fn event(s: Sink) { EVENTS.with(|v| v.borrow_mut().push(s)); }
mod syscall { #[derive(Debug, PartialEq)] pub enum SyscallResult { Ok(u64), Err(u64) } }
mod fs { pub mod devfs {
    pub fn redirect_serial_write(b: &[u8]) { crate::event(crate::Sink::Serial(b.to_vec())) }
}}
mod times {
    pub fn vt_was_written(vt: usize, bytes: usize) { crate::event(crate::Sink::Written(vt, bytes)) }
}
mod revoke { pub fn vt_revoked_since(_: usize, _: u64) -> bool { false } }
struct Pair;
impl Pair {
    fn master_closed(&self) -> bool { false }
    fn revoked_since(&self, _: u64) -> bool { false }
}
struct Screen;
impl Screen {
    fn vt(&self) -> usize { 3 }
    fn write_redirected(&self, bytes: &[u8], nb: bool, _: u64) -> Result<usize, i32> {
        event(Sink::Screen);
        if nb { Err(11) } else { Ok(bytes.len()) }
    }
}
mod pty { pub mod io {
    use crate::{syscall::SyscallResult, Pair, event, Sink};
    pub fn write_slave(_: &Pair, _: &[u8], nb: bool, _: u64) -> SyscallResult {
        event(Sink::Slave);
        if nb { SyscallResult::Err(11) } else { SyscallResult::Ok(1) }
    }
}}
#[derive(Clone)]
enum Target { Screen(Weak<Screen>, u64), Slave(Weak<Pair>, u64) }
struct Route(Option<Target>);
impl Route {
    fn acquire(&self) -> Option<((), Target)> { Some(((), self.0.clone()?)) }
}
static REDIRECT: Lock<Route> = Lock(Mutex::new(Route(None)));
mod vt_ioctl {
    use super::*;
    @redirect
}

pub mod termios { @termios }
#[path = "@kernel/serial_tx_queue.rs"] mod serial_tx_queue;
type TxQueue = serial_tx_queue::TxQueue<1024>;
type Routed = serial_tx_queue::TxQueue<512>;
const TX_IDLE: u8 = 0;
const TX_ARMED: u8 = 1;
static TX_STATE: AtomicU8 = AtomicU8::new(TX_IDLE);
struct Com1 { queue: TxQueue, routed: Routed }
enum Sent { Empty, Full, Byte }
mod panic_serial {
    pub fn closed() -> bool { false }
    pub fn owns() -> bool { false }
}
fn send_byte(_: &mut TxQueue) -> Sent { panic!("drained stopped queue") }
fn wait_for_console_room() { panic!("unexpected wait") }
fn write_com1_ier(armed: bool) { assert!(armed) }
@wire
@transmit
static SERIAL1: Lock<Com1> = Lock(Mutex::new(Com1 { queue: TxQueue::new(), routed: Routed::new() }));
static TX_STOPPED: AtomicBool = AtomicBool::new(true);
#[derive(Clone, Copy)]
enum Writer { Tty }
mod serial_writer {
    pub(super) fn lead(_: super::Writer, _: &[u8]) -> &'static [u8] { b"" }
    pub(super) fn wrote(_: super::Writer, _: u8) {}
}
mod log_buffer {
    pub(super) fn capture_serial_output<'a>(_: super::Writer, _: impl Iterator<Item=&'a u8>) {}
}
fn arch_without_interrupts<R>(run: impl FnOnce() -> R) -> R { run() }
fn refill_room(q: &mut TxQueue) -> bool { q.room > 0 }
fn write_com1_data(b: &[u8]) { event(Sink::Serial(b.to_vec())) }
@serial

mod delivery {
    use super::*;

    #[test]
    fn overflow_signal() {
        for (c, sig) in [(3, 2), (26, 20), (28, 3)] {
            assert_eq!(tty::signal_after_overflow(c), [sig]);
        }
    }

    #[test]
    fn admit_whole_record() {
        for size in [3000, 4096] {
            STDIN_BUFFER.lock().flush();
            let mut d = tty::LineDiscipline::new();
            for n in [2000, size] {
                for _ in 1..n { d.input_char(b'x', &mut |_| {}); }
                d.input_char(b'\n', &mut |_| {});
                admit(0, &mut d);
            }
            let mut out = [0; 4096];
            assert_eq!(STDIN_BUFFER.lock().read_bytes(&mut out), 2000);
            assert!(STDIN_BUFFER.lock().is_empty());
            assert_eq!(admit(0, &mut d), Some(true));
            assert_eq!(STDIN_BUFFER.lock().available(), size);
            #[cfg(target_arch = "aarch64")]
            assert_eq!(STDIN_BUFFER.lock().front_byte(), Some(b'x'));
            assert_eq!(STDIN_BUFFER.lock().read_bytes(&mut out), size);
            assert_eq!(out[size - 1], b'\n');
        }
    }

    #[test]
    fn serial_before_flow() {
        use syscall::SyscallResult::{Err, Ok};
        let pair = Arc::new(Pair);
        let screen = Arc::new(Screen);
        // Only a write that is taken moves the times of the terminal it goes to
        // (`write_slave` moves those of a pseudo-terminal).
        for (target, nb, result, legs) in [
            (Target::Slave(Arc::downgrade(&pair), 0), true, Err(11), vec![Sink::Slave]),
            (Target::Slave(Arc::downgrade(&pair), 0), false, Ok(1), vec![Sink::Slave]),
            (Target::Screen(Arc::downgrade(&screen), 0), true, Err(11), vec![Sink::Screen]),
            (Target::Screen(Arc::downgrade(&screen), 0), false, Ok(3), vec![Sink::Screen, Sink::Written(3, 3)]),
        ] {
            REDIRECT.lock().0 = Some(target);
            assert_eq!(vt_ioctl::redirected_write(b"abc", nb), Some(result));
            let expected: Vec<_> = [Sink::Serial(b"abc".to_vec())].into_iter().chain(legs).collect();
            EVENTS.with(|events| assert_eq!(events.take(), expected));
        }
    }

    #[test]
    fn login_settings() {
        use termios::{cc, iflag, lflag, oflag};
        let mut t = termios::Termios {
            c_iflag: 0, c_oflag: 0, c_lflag: 0, c_cflag: 0, c_line: 0,
            c_cc: [0; termios::cc::NCCS], c_ispeed: 0, c_ospeed: 0,
        };
        t.c_cc[termios::cc::VTIME] = 12;
        @login
        assert_eq!((t.c_cc[termios::cc::VMIN], t.c_cc[termios::cc::VTIME]), (1, 0));
    }

    #[test]
    fn stopped_serial() {
        assert!(SERIAL1.lock().queue.push(b'x', false));
        write_redirected(b"a\x08\x7f");
        assert_eq!(TX_STATE.load(std::sync::atomic::Ordering::Acquire), TX_ARMED);
        let mut s = SERIAL1.lock();
        assert!(matches!(transmit_byte(&mut s), Sent::Full));
        s.queue.room = 7;
        for &b in b"a\x08 \x08\x08 \x08" {
            assert!(matches!(transmit_byte(&mut s), Sent::Byte));
            EVENTS.with(|events| assert_eq!(events.take(), [Sink::Serial(vec![b])]));
        }
        assert_eq!((s.routed.len, s.queue.len, s.queue.room), (0, 1, 0));
        assert_eq!(s.queue.flush_terminal(), None);
    }
}
