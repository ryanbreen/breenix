// A model of the loopback queue's delivery (DEV-780). `tests/loopback_pump_structure.rs`
// appends the kernel's own functions to this file and compiles the two together.
//
// A sender, a receiver that answers, and the pump each have a processor. Every access to
// a word that they share is a step, and `explore` runs every order of the steps with up to
// `SWITCHES` switches that no wait asks for. No timer ticks here and no interrupt comes
// unless a case says so, so a packet that waits for one is found at the end of the run.

#![allow(dead_code, unused_imports, unused_variables, unused_mut, static_mut_refs)]

use std::cell::{Cell, UnsafeCell};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar as HostCondvar, Mutex as HostMutex, MutexGuard as HostGuard};

const SENDER: usize = 0;
const RECEIVER: usize = 1;
const PUMP: usize = 2;
const ACTORS: usize = 3;
const SWITCHES: usize = 2;
const MOST_STEPS: usize = 4000;

// ------------------------------------------------------------ every order of the steps

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status { Ready, Waits, Asleep, Ended }

struct Run {
    turn: usize,
    status: [Status; ACTORS],
    trail: Vec<(usize, usize)>,
    at: usize,
    switches: usize,
    steps: usize,
    over: bool,
    stuck: bool,
}

static RUN: HostMutex<Option<Run>> = HostMutex::new(None);
static TURN: HostCondvar = HostCondvar::new();

thread_local! {
    static ME: Cell<usize> = const { Cell::new(0) };
    static MASKED: Cell<bool> = const { Cell::new(false) };
    static INTERRUPTS: Cell<usize> = const { Cell::new(0) };
}

struct Over;
fn me() -> usize { ME.with(Cell::get) }
fn run() -> HostGuard<'static, Option<Run>> { RUN.lock().unwrap_or_else(|held| held.into_inner()) }

fn decide(run: &mut Run, options: usize) -> usize {
    if options < 2 { return 0; }
    if run.at == run.trail.len() { run.trail.push((0, options)); }
    let (choice, of) = run.trail[run.at];
    assert_eq!(of, options, "a run did not repeat");
    run.at += 1;
    choice
}

fn choose(run: &mut Run, current: usize) {
    run.steps += 1;
    if run.steps > MOST_STEPS { run.stuck = true; run.over = true; return; }
    let goes_on = run.status[current] == Status::Ready;
    let mut options: Vec<usize> = Vec::new();
    if goes_on { options.push(current); }
    if !goes_on || run.switches < SWITCHES {
        options.extend((0..ACTORS).filter(|&actor| actor != current && run.status[actor] == Status::Ready));
    }
    if options.is_empty() {
        // Whoever waits for another looks again, when nobody is left to change anything first.
        options.extend((0..ACTORS).filter(|&actor| run.status[actor] == Status::Waits));
        for &actor in &options { run.status[actor] = Status::Ready; }
    }
    if options.is_empty() { run.over = true; return; }
    let next = options[decide(run, options.len())];
    if goes_on && next != current { run.switches += 1; }
    run.turn = next;
}

fn wait_turn(mut held: HostGuard<'static, Option<Run>>) -> HostGuard<'static, Option<Run>> {
    TURN.notify_all();
    loop {
        let run = held.as_ref().unwrap();
        if run.over { drop(held); std::panic::resume_unwind(Box::new(Over)); }
        if run.turn == me() { return held; }
        held = TURN.wait(held).unwrap();
    }
}

fn step_as(status: Status) {
    let mut held = run();
    let state = held.as_mut().unwrap();
    state.status[me()] = status;
    choose(state, me());
    let mut held = wait_turn(held);
    held.as_mut().unwrap().status[me()] = Status::Ready;
}

/// One access to what the processors share. An interrupt may come first.
fn step() {
    if !MASKED.with(Cell::get) && INTERRUPTS.with(Cell::get) != 0 {
        let take = { let mut held = run(); decide(held.as_mut().unwrap(), 2) == 1 };
        if take {
            INTERRUPTS.with(|left| left.set(left.get() - 1));
            interrupt();
        }
    }
    step_as(Status::Ready);
}

/// What was written may be what another waits for.
fn wrote() {
    let mut held = run();
    for status in held.as_mut().unwrap().status.iter_mut() {
        if *status == Status::Waits { *status = Status::Ready; }
    }
}

fn spin_loop() { step_as(Status::Waits); }

// ------------------------------------------------------------ what the kernel's text names

pub struct Word(std::sync::atomic::AtomicUsize);
impl Word {
    const fn new(value: usize) -> Self { Self(std::sync::atomic::AtomicUsize::new(value)) }
    fn load(&self, _: Ordering) -> usize { step(); self.0.load(Ordering::SeqCst) }
    fn store(&self, value: usize, _: Ordering) { step(); self.0.store(value, Ordering::SeqCst); wrote(); }
    fn fetch_add(&self, value: usize, _: Ordering) -> usize { step(); let old = self.0.fetch_add(value, Ordering::SeqCst); wrote(); old }
    fn fetch_sub(&self, value: usize, _: Ordering) -> usize { step(); let old = self.0.fetch_sub(value, Ordering::SeqCst); wrote(); old }
}
pub struct Owner(AtomicU64);
impl Owner {
    fn load(&self, _: Ordering) -> u64 { step(); self.0.load(Ordering::SeqCst) }
    fn compare_exchange(&self, old: u64, new: u64, _: Ordering, _: Ordering) -> Result<u64, u64> {
        step();
        let found = self.0.compare_exchange(old, new, Ordering::SeqCst, Ordering::SeqCst);
        wrote();
        found
    }
}

/// A lock that is waited for in steps.
pub struct Mutex<T> { held: std::sync::atomic::AtomicBool, value: UnsafeCell<T> }
unsafe impl<T> Sync for Mutex<T> {}
pub struct Held<'a, T>(&'a Mutex<T>);
impl<T> Mutex<T> {
    const fn new(value: T) -> Self { Self { held: std::sync::atomic::AtomicBool::new(false), value: UnsafeCell::new(value) } }
    fn lock(&self) -> Held<'_, T> {
        step();
        while self.held.swap(true, Ordering::SeqCst) { spin_loop(); }
        Held(self)
    }
}
impl<T> Drop for Held<'_, T> { fn drop(&mut self) { self.0.held.store(false, Ordering::SeqCst); wrote(); } }
impl<T> Deref for Held<'_, T> { type Target = T; fn deref(&self) -> &T { unsafe { &*self.0.value.get() } } }
impl<T> DerefMut for Held<'_, T> { fn deref_mut(&mut self) -> &mut T { unsafe { &mut *self.0.value.get() } } }

static LOOPBACK_QUEUE: Mutex<Vec<LoopbackPacket>> = Mutex::new(Vec::new());
static LOOPBACK_RETRY: Mutex<Vec<LoopbackPacket>> = Mutex::new(Vec::new());
static LOOPBACK_QUEUE_DEPTH: Word = Word::new(0);
static LOOPBACK_RETRY_DEPTH: Word = Word::new(0);
static LOOPBACK_IN_FLIGHT: Word = Word::new(0);
static LOOPBACK_DRAIN_OWNER: Owner = Owner(AtomicU64::new(0));
static LOOPBACK_QUEUE_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LOOPBACK_WORK_QUEUED_TOTAL: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_TICKET: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_CONTENDED: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DRAIN_COMPLETED: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DROPPED_FULL: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_DELIVERY_RETRIES: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_SOFTIRQ_RAISES: AtomicU64 = AtomicU64::new(0);
static IDLE_LOOPBACK_DRAIN_CALLS: AtomicU64 = AtomicU64::new(0);
const MAX_LOOPBACK_QUEUE_BYTES: usize = 1 << 20;
const MAX_DRAIN_ROUNDS: usize = 2;

pub struct LoopbackPacket {
    data: Vec<u8>,
    link: interface::Link,
    wire: Option<Arc<tunnel::Device>>,
    looped: Option<socket::packet::Looped>,
    pass: Pass,
    queued_at_tick: u64,
}
impl Drop for LoopbackPacket { fn drop(&mut self) { loopback_work_done(); } }
#[derive(Default)]
pub struct Pass;
#[derive(Debug)]
pub enum TxError { NoBufs }
pub enum LoopbackDrainSource { Pump, Syscall, Idle, Softirq }
fn note_loopback_residency(_: u64, _: LoopbackDrainSource) {}
impl Clone for LoopbackDrainSource { fn clone(&self) -> Self { *self } }
impl Copy for LoopbackDrainSource {}

mod interface { #[derive(Clone, Copy)] pub struct Link; }
mod tunnel {
    pub struct Device;
    pub fn receive(_: &Device, _: &[u8], _: &mut super::Pass) -> super::ipv4::Handled { unreachable!() }
}
mod inet6 { pub fn handle_local(_: &[u8], _: super::interface::Link, _: &mut super::Pass) -> super::ipv4::Handled { unreachable!() } }
mod time { pub fn get_ticks() -> u64 { 0 } }
mod tracing {
    pub mod providers { pub mod net_rx { pub fn count_local(_: usize) {} pub fn count_local_dropped() {} } }
}
mod socket {
    pub mod packet { pub struct Looped; impl Looped { pub fn tap(self, _: &[u8]) {} } }
    pub mod object { pub struct DeferRelease; impl DeferRelease { pub fn enter() -> Self { Self } } }
}
mod tcp {
    pub fn drain_deferred_tx() {}
    pub fn output_waits() -> bool { false }
}

/// A packet is two bytes: its number, and how many answers its delivery queues, each of
/// which has one fewer of its own.
mod ipv4 {
    #[derive(PartialEq)]
    pub enum Handled { Done, Retry }
    pub struct Ipv4Packet { pub link: super::interface::Link, data: [u8; 2] }
    impl Ipv4Packet {
        pub fn parse(data: &[u8]) -> Option<Self> { Some(Self { link: super::interface::Link, data: [data[0], data[1]] }) }
    }
    pub fn handle_loopback_ipv4(packet: &Ipv4Packet, _: &mut super::Pass) -> Handled {
        super::step();
        if super::REGISTRY_HELD.load(super::Ordering::SeqCst) { return Handled::Retry; }
        super::DELIVERED.lock().unwrap().push(packet.data[0]);
        if packet.data[1] != 0 { super::send(packet.data[0] + 10, packet.data[1] - 1); }
        Handled::Done
    }
}
static REGISTRY_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SENT: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());
static DELIVERED: HostMutex<Vec<u8>> = HostMutex::new(Vec::new());

fn send(number: u8, answers: u8) {
    SENT.lock().unwrap().push(number);
    enqueue(vec![number, answers], interface::Link, None, None, Pass).unwrap();
}

// ------------------------------------------------------------ a processor

#[path = "@CONTEXT_COUNT@"]
pub mod context_count;
mod arch_impl { pub use super::context_count; }
use context_count::*;

static COUNT: [std::sync::atomic::AtomicU32; ACTORS] = [const { std::sync::atomic::AtomicU32::new(0) }; ACTORS];
static POSTED: [std::sync::atomic::AtomicU32; ACTORS] = [const { std::sync::atomic::AtomicU32::new(0) }; ACTORS];
static IN_SYSCALL: [std::sync::atomic::AtomicBool; ACTORS] = [const { std::sync::atomic::AtomicBool::new(false) }; ACTORS];

fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let was = MASKED.with(|masked| masked.replace(true));
    let value = f();
    MASKED.with(|masked| masked.set(was));
    value
}

mod per_cpu {
    use super::*;
    pub fn context_count() -> u32 { COUNT[me()].load(Ordering::SeqCst) }
    pub fn deferred_pending() -> u32 { POSTED[me()].load(Ordering::SeqCst) }
    pub fn post_deferred(nr: u32) { POSTED[me()].fetch_or(1 << nr, Ordering::SeqCst); }
    pub fn clear_deferred(nr: u32) { POSTED[me()].fetch_and(!(1 << nr), Ordering::SeqCst); }
    pub fn preemption_hold() { COUNT[me()].fetch_add(PREEMPTION_ONE, Ordering::SeqCst); }
    /// As on both processors: the release of the last hold runs what is posted.
    pub fn preemption_release() {
        if COUNT[me()].fetch_sub(PREEMPTION_ONE, Ordering::SeqCst) == PREEMPTION_ONE && !MASKED.with(Cell::get) {
            run_deferred();
        }
    }
}
pub mod thread { pub fn current_in_syscall() -> bool { super::IN_SYSCALL[super::me()].load(super::Ordering::SeqCst) } }
mod task {
    pub use super::{deferred_work, scheduler, thread};
    pub fn report_dispatch_strand_census_heartbeat() {}
}
mod net { pub mod loopback_pump { pub use crate::wake_loopback_pump; } }

/// The network lock: on ARM64 it masks interrupts.
pub struct NetLockGuard(bool);
fn net_lock_guard() -> NetLockGuard { NetLockGuard(MASKED.with(|masked| masked.replace(true))) }
impl Drop for NetLockGuard { fn drop(&mut self) { MASKED.with(|masked| masked.set(self.0)); } }

fn run_deferred() {
    if COUNT[me()].load(Ordering::SeqCst) & BARS_DEFERRED != 0 { return; }
    while deferred_work::take_network_work() {
        COUNT[me()].fetch_add(DEFERRED_RUNNING, Ordering::SeqCst);
        // `receive_deferred`, whose loopback half this is.
        drain_loopback_rounds(MAX_DRAIN_ROUNDS, LoopbackDrainSource::Softirq);
        COUNT[me()].fetch_sub(DEFERRED_RUNNING, Ordering::SeqCst);
    }
}

fn interrupt() {
    if COUNT[me()].load(Ordering::SeqCst) & INTERRUPT_MASK == 0 { run_deferred(); }
}

// ------------------------------------------------------------ the scheduler and the pump

static PUMP_BLOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static WAKES: AtomicU64 = AtomicU64::new(0);

pub mod scheduler {
    use super::*;
    pub struct Current;
    impl Current { pub fn block_current(&mut self) { step(); PUMP_BLOCKED.store(true, Ordering::SeqCst); } }
    pub fn current_thread_id() -> Option<u64> { Some(1) }
    pub fn with_current<R>(f: impl FnOnce(&mut Current) -> R) -> Option<R> { Some(f(&mut Current)) }
    pub fn unblock_thread(_: u64) { ready(); }
    pub fn yield_current() { spin_loop(); }
}
fn ready() {
    step();
    PUMP_BLOCKED.store(false, Ordering::SeqCst);
    let mut held = run();
    let status = &mut held.as_mut().unwrap().status[PUMP];
    if *status == Status::Asleep { *status = Status::Ready; }
}
/// Counted when it is another that wakes the pump. Its own answers ask for it too, while it runs.
pub fn wake_loopback_pump() {
    if me() != PUMP { WAKES.fetch_add(1, Ordering::SeqCst); }
    ready();
}
/// A processor leaves its thread: `schedule`, whose own text another check holds to this.
fn schedule() {
    if loopback_queue_has_work() && loopback_delivery_is_due_here() { ready(); }
}
/// The pump's sleep, which a wake ends.
fn arch_halt_while_blocked() {
    schedule();
    while PUMP_BLOCKED.load(Ordering::SeqCst) { step_as(Status::Asleep); }
}
fn without_interrupts<R>(f: impl FnOnce() -> R) -> R { arch_without_interrupts(f) }

static LOOPBACK_PUMP_TID: AtomicU64 = AtomicU64::new(1);
static LOOPBACK_PUMP_PASSES: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_PUMP_REARMS: AtomicU64 = AtomicU64::new(0);
const PUMP_ROUNDS_PER_PASS: usize = 1;

fn pump() {
    arch_halt_while_blocked();
    loopback_pump_fn();
}

// ------------------------------------------------------------ senders

/// What a program's call does before it sends.
fn enter_syscall() {
    per_cpu::preemption_hold();
    IN_SYSCALL[me()].store(true, Ordering::SeqCst);
}
/// And as it goes back to its program.
fn leave_syscall() {
    IN_SYSCALL[me()].store(false, Ordering::SeqCst);
    per_cpu::preemption_release();
}
/// The program's thread ends, or sleeps: the processor goes to another with its count at 0, and
/// no interrupt comes to it again.
fn leave_processor() {
    IN_SYSCALL[me()].store(false, Ordering::SeqCst);
    COUNT[me()].store(0, Ordering::SeqCst);
    schedule();
}

fn nobody() {}

fn answers() {
    enter_syscall();
    send(50, 0);
    drain_loopback_queue();
    leave_syscall();
}

/// Run `sender` and `receiver` in every order. Returns the fewest and the most wakes of the pump.
fn explore(interrupts: usize, sender: fn(), receiver: fn()) -> (u64, u64) {
    let (mut trail, mut runs, mut wakes) = (Vec::new(), 0u64, (u64::MAX, 0));
    loop {
        for cpu in 0..ACTORS {
            COUNT[cpu].store(0, Ordering::SeqCst);
            POSTED[cpu].store(0, Ordering::SeqCst);
            IN_SYSCALL[cpu].store(false, Ordering::SeqCst);
        }
        PUMP_BLOCKED.store(true, Ordering::SeqCst);
        WAKES.store(0, Ordering::SeqCst);
        LOOPBACK_DRAIN_OWNER.0.store(0, Ordering::SeqCst);
        REGISTRY_HELD.store(false, Ordering::SeqCst);
        SENT.lock().unwrap().clear();
        DELIVERED.lock().unwrap().clear();
        *run() = Some(Run { turn: SENDER, status: [Status::Ready; ACTORS], trail, at: 0, switches: 0, steps: 0, over: false, stuck: false });
        let actors: [fn(); ACTORS] = [sender, receiver, pump];
        let threads = actors.map(|actor| (actor, ())).into_iter().enumerate().map(|(index, (actor, ()))| {
            std::thread::spawn(move || {
                ME.with(|me| me.set(index));
                INTERRUPTS.with(|left| left.set(if index == SENDER { interrupts } else { 0 }));
                let ended = std::panic::catch_unwind(|| { drop(wait_turn(run())); actor(); });
                match ended {
                    Err(reason) if reason.is::<Over>() => return,
                    Err(reason) => { run().as_mut().unwrap().over = true; TURN.notify_all(); std::panic::resume_unwind(reason) }
                    Ok(()) => {}
                }
                let mut held = run();
                let state = held.as_mut().unwrap();
                state.status[index] = Status::Ended;
                choose(state, index);
                TURN.notify_all();
            })
        }).collect::<Vec<_>>();
        for thread in threads { thread.join().expect("an actor failed"); }
        let state = run().take().unwrap();
        runs += 1;
        let (mut sent, mut delivered) = (SENT.lock().unwrap().clone(), DELIVERED.lock().unwrap().clone());
        sent.sort();
        delivered.sort();
        if state.stuck || sent != delivered {
            eprintln!("LOST: sent {sent:?}, delivered {delivered:?}, stuck {}, order {:?}", state.stuck, state.trail);
            std::process::exit(1);
        }
        let woken = WAKES.load(Ordering::SeqCst);
        wakes = (wakes.0.min(woken), wakes.1.max(woken));
        trail = state.trail;
        trail.truncate(state.at);
        loop {
            match trail.pop() {
                None => { println!("{runs} orders, {} to {} wakes of the pump", wakes.0, wakes.1); return wakes; }
                Some((choice, of)) if choice + 1 < of => { trail.push((choice + 1, of)); break; }
                Some(_) => {}
            }
        }
    }
}

// ------------------------------------------------------------ the kernel's own functions

