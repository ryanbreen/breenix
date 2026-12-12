#!/usr/bin/env python3
"""The review of f498c4d71 (#3426): a reading release's record is one state.

Test-control op 6 ends with `release_kept_spans` (kernel/src/memory/large.rs),
which stamps each span arena's spans and bytes, reads MemFree after its flush,
and publishes both under its epoch (`span_release last= complete= free_pages=`
and the `span_slack_<arena>` rows). The suite runner takes a reading from that
record only when `last == complete` and every arena row carries that epoch
(libs/libbreenix/src/suite_memory.rs, `release_stamp`). Two Majors:

1. A span map or unmap on another CPU can straddle the release. `map_span`
   takes 512 frames before it counts the span, and the arena adopts it later
   still; `unmap_span` counts the span before its frames go back. Both
   counter checks can pass while 512 frames are charged that no stamp shows.
   Once they return, a real 49-page leak reads -463 and passes.
2. Two releases can overlap. Each stores its free count and then its epoch,
   so the older one's free count can be published under the newer epoch,
   with the newer one's arena rows.

This test compiles the production `map_span`, `unmap_span`, `try_unmap_kept`,
`drain_retained`, `span_allocate`, `span_free`, `release_kept_spans` and
`write_stats` out of large.rs, with its counters and whatever span-operation
guard it defines, against stand-in frames, windows and one arena under a
modelled lock. Two host threads take turns at a baton: each stand-in call and
each operation on large.rs's atomics is a switch point, and a schedule says
how many points each thread passes before the other runs. Every schedule of
the form "A runs a points, B runs b points, A finishes, B finishes" (and the
same with B first) is run, a fixed interleaving each, for:

- a span allocation that maps a span, against a release;
- a span free that unmaps one, against a release;
- 7.2's drain giving back a kept span, against a release;
- two releases, with 7 frames taken between them.

After each schedule the record is read through `write_stats`. When the runner
would accept it, its free count must be the one the release of that epoch
measured, and that count plus the frames outside spans plus 512 per stamped
span must be every frame there is. Controls: a release that runs alone,
before or after the other operation, is accepted.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
large_rs = (ROOT / "kernel/src/memory/large.rs").read_text()


def item(source, marker, start=0):
    """The item that starts at `marker`: through `;` for a unit or tuple
    struct with no body, otherwise through its closing brace."""
    at = source.index(marker, start)
    brace = source.find("{", at)
    semi = source.find(";", at)
    if semi >= 0 and (brace < 0 or semi < brace):
        return source[at:semi + 1]
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[at:pos]


def function(name):
    return item(large_rs, "fn " + name + "(")


# The span-operation guard and the release's exclusion, where large.rs has
# them: each type and its impls.
guards = []
for name in ("SpanOp", "ReleaseTurn"):
    if not re.search(r"^struct " + name + r"\b", large_rs, re.M):
        continue
    guards.append(item(large_rs, "struct " + name))
    for found in re.finditer(r"^impl(?:<[^>]*>)? (?:\w+ for )?" + name + r"\b", large_rs, re.M):
        guards.append(item(large_rs, found.group(0), found.start()))

statics = re.findall(r"^static (\w+): (AtomicU64|AtomicUsize|AtomicBool) = \2::new\(([^)]*)\);$", large_rs, re.M)
if not any(name == "RELEASE_LAST" for name, _, _ in statics):
    sys.exit("large.rs no longer counts release epochs in RELEASE_LAST; revisit this test")
declared = "\n".join(f'static {name}: {kind} = {kind}::named("{name}", {init});' for name, kind, init in statics)
reset = "\n".join(f"    {name}.reset({init});" for name, _, init in statics)
consts = "\n".join(re.findall(r"^const (?:SPAN_FRAMES|SHARED|SLAB_STAMP_TRIES|SLAB_SETTLE_SPINS|PURGE_RUNS|READING_SLACK_PAGES): [^;]+;$", large_rs, re.M))
released = "#[derive(Clone, Copy)]\n" + item(large_rs, "struct Released {")
functions = "\n\n".join(function(name) for name in [
    "map_span", "unmap_span", "try_unmap_kept", "drain_retained", "release_kept_spans",
    "span_allocate", "span_free", "write_stats", "mapped_frames", "purge_arena", "recommit_allocate",
])

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unused_unsafe, unexpected_cfgs)]
use core::alloc::Layout;
use core::fmt::Write as _;
use core::ptr::NonNull;
use std::cell::{Cell, UnsafeCell};
use std::collections::HashMap;
use std::sync::atomic::{self as std_atomic, Ordering};
use std::sync::{Condvar, Mutex};

// ---- The baton: two threads, one runs at a time, switching at fixed points.

mod sched {
    use super::*;

    pub const FOREVER: usize = usize::MAX;

    struct State {
        segments: Vec<(usize, usize)>,
        segment: usize,
        left: usize,
        owner: usize,
        done: [bool; 2],
        steps: [usize; 2],
    }

    /// The switch points each thread passed in the last run.
    pub fn steps() -> [usize; 2] {
        STATE.lock().unwrap().as_ref().unwrap().steps
    }

    static STATE: Mutex<Option<State>> = Mutex::new(None);
    static TURN: Condvar = Condvar::new();

    thread_local! {
        static ME: Cell<usize> = const { Cell::new(usize::MAX) };
    }

    pub fn me() -> usize {
        ME.with(Cell::get)
    }

    /// A switch point: the running thread passes it, or hands the baton on
    /// when its segment has used its points.
    pub fn step() {
        pass(false)
    }

    /// The running thread cannot go on (a lock it waits for is held): its
    /// segment ends here.
    pub fn block() {
        pass(true)
    }

    fn advance(state: &mut State, me: usize) {
        loop {
            state.segment += 1;
            if let Some(&(thread, points)) = state.segments.get(state.segment) {
                if !state.done[thread] {
                    state.owner = thread;
                    state.left = points;
                    return;
                }
                continue;
            }
            state.segment = state.segments.len();
            state.owner = if !state.done[1 - me] { 1 - me } else { me };
            state.left = FOREVER;
            return;
        }
    }

    fn pass(blocked: bool) {
        let me = me();
        if me == usize::MAX {
            return;
        }
        let mut guard = STATE.lock().unwrap();
        let state = guard.as_mut().unwrap();
        state.steps[me] += 1;
        if !blocked && state.left == FOREVER {
            return;
        }
        if !blocked && state.left > 0 {
            state.left -= 1;
            return;
        }
        advance(state, me);
        TURN.notify_all();
        while guard.as_ref().unwrap().owner != me {
            guard = TURN.wait(guard).unwrap();
        }
    }

    /// Run `bodies[0]` and `bodies[1]` on two threads under `segments`:
    /// (thread, points) pairs, each thread passing that many switch points
    /// before the next segment's thread runs.
    pub fn run(segments: Vec<(usize, usize)>, bodies: [fn(); 2]) {
        let (owner, left) = segments[0];
        *STATE.lock().unwrap() = Some(State { segments, segment: 0, left, owner, done: [false; 2], steps: [0; 2] });
        let threads: Vec<_> = (0..2)
            .map(|id| {
                let body = bodies[id];
                std::thread::spawn(move || {
                    ME.with(|me| me.set(id));
                    {
                        let mut guard = STATE.lock().unwrap();
                        while guard.as_ref().unwrap().owner != id {
                            guard = TURN.wait(guard).unwrap();
                        }
                    }
                    step();
                    body();
                    let mut guard = STATE.lock().unwrap();
                    let state = guard.as_mut().unwrap();
                    state.done[id] = true;
                    if state.owner == id {
                        advance(state, id);
                    }
                    TURN.notify_all();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}

use sched::step;

// ---- large.rs's atomics: each operation is a switch point.

thread_local! {
    /// The epoch this thread's release took, from its RELEASE_LAST increment.
    static EPOCH: Cell<u64> = const { Cell::new(0) };
}

pub struct AtomicU64 {
    name: &'static str,
    value: std_atomic::AtomicU64,
}

impl AtomicU64 {
    pub const fn named(name: &'static str, value: u64) -> Self {
        Self { name, value: std_atomic::AtomicU64::new(value) }
    }
    fn reset(&self, value: u64) {
        self.value.store(value, Ordering::SeqCst);
    }
    pub fn load(&self, order: Ordering) -> u64 {
        step();
        self.value.load(order)
    }
    pub fn store(&self, value: u64, order: Ordering) {
        step();
        self.value.store(value, order)
    }
    pub fn fetch_add(&self, value: u64, order: Ordering) -> u64 {
        step();
        let before = self.value.fetch_add(value, order);
        if self.name == "RELEASE_LAST" {
            EPOCH.with(|epoch| epoch.set(before + value));
        }
        before
    }
    pub fn fetch_sub(&self, value: u64, order: Ordering) -> u64 {
        step();
        self.value.fetch_sub(value, order)
    }
    pub fn fetch_max(&self, value: u64, order: Ordering) -> u64 {
        step();
        self.value.fetch_max(value, order)
    }
}

pub struct AtomicUsize {
    value: std_atomic::AtomicUsize,
}

impl AtomicUsize {
    pub const fn named(_: &'static str, value: usize) -> Self {
        Self { value: std_atomic::AtomicUsize::new(value) }
    }
    fn reset(&self, value: usize) {
        self.value.store(value, Ordering::SeqCst);
    }
    pub fn load(&self, order: Ordering) -> usize {
        step();
        self.value.load(order)
    }
    pub fn store(&self, value: usize, order: Ordering) {
        step();
        self.value.store(value, order)
    }
}

pub struct AtomicBool {
    value: std_atomic::AtomicBool,
}

impl AtomicBool {
    pub const fn named(_: &'static str, value: bool) -> Self {
        Self { value: std_atomic::AtomicBool::new(value) }
    }
    fn reset(&self, value: bool) {
        self.value.store(value, Ordering::SeqCst);
    }
    pub fn load(&self, order: Ordering) -> bool {
        step();
        self.value.load(order)
    }
    pub fn store(&self, value: bool, order: Ordering) {
        step();
        self.value.store(value, order)
    }
    pub fn swap(&self, value: bool, order: Ordering) -> bool {
        step();
        self.value.swap(value, order)
    }
    pub fn compare_exchange(&self, current: bool, new: bool, success: Ordering, failure: Ordering) -> Result<bool, bool> {
        step();
        self.value.compare_exchange(current, new, success, failure)
    }
}

// ---- The world: frames, the span window, one arena.

const SPAN_BYTES: usize = 2 << 20;
const PAGE: u64 = 4096;
const SPAN_PAGES: i64 = 512;

static FREE: std_atomic::AtomicI64 = std_atomic::AtomicI64::new(0);
static PENDING: std_atomic::AtomicI64 = std_atomic::AtomicI64::new(0);
static OTHER: std_atomic::AtomicI64 = std_atomic::AtomicI64::new(0);
static NEXT_BASE: std_atomic::AtomicU64 = std_atomic::AtomicU64::new(0);
/// Each release's measured free count and the frames outside spans then.
static MEASURED: Mutex<Option<HashMap<u64, (i64, i64)>>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub start: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum Ctx {
    Normal,
}

impl Ctx {
    pub fn may_wait(self) -> bool {
        true
    }
    pub fn may_map(self) -> bool {
        true
    }
}

#[derive(Debug)]
pub enum AllocError {
    Refused,
    NoFrames,
}

pub enum Miss {
    TooLarge,
    NeedSpan,
}

pub struct Unmapped<T> {
    pub base: NonNull<u8>,
    pub token: T,
    pub unmapped_pages: usize,
}

#[derive(Clone, Copy)]
pub enum WindowId {
    Span,
}

pub struct Mismatch {
    pub usable: usize,
}

struct Frames {
    count: u64,
}

impl Frames {
    fn take(count: u64) -> Result<Frames, AllocError> {
        step();
        FREE.fetch_sub(count as i64, Ordering::SeqCst);
        step();
        Ok(Frames { count })
    }
    fn pop(&mut self) -> u64 {
        assert!(self.count != 0, "a mapping took more frames than it reserved");
        self.count -= 1;
        0
    }
    fn give_back(&mut self) {
        FREE.fetch_add(self.count as i64, Ordering::SeqCst);
        self.count = 0;
    }
}

mod kva {
    use super::*;
    pub fn lowered(ctx: Ctx) -> Ctx {
        ctx
    }
    pub fn reserve(_: WindowId, len: u64, _: u64, _: Ctx) -> Result<Allocation, AllocError> {
        step();
        Ok(Allocation { start: NEXT_BASE.fetch_add(len, Ordering::SeqCst) })
    }
    pub fn map(_: &Allocation, len: u64, mut frame_at: impl FnMut(u64) -> u64, _: Ctx) -> Result<(), AllocError> {
        step();
        for offset in (0..len).step_by(PAGE as usize) {
            frame_at(offset);
        }
        step();
        Ok(())
    }
    /// The unmapped span's frames wait for the window's flush.
    pub fn release(_: WindowId, _: Allocation, _: Ctx) {
        step();
        PENDING.fetch_add(SPAN_PAGES, Ordering::SeqCst);
        step();
    }
    /// ARM64's: the frames come back at once.
    pub fn try_release(_: WindowId, _: Allocation) -> Result<usize, Allocation> {
        step();
        FREE.fetch_add(SPAN_PAGES, Ordering::SeqCst);
        step();
        Ok(SPAN_PAGES as usize)
    }
    /// The arena model holds no run (`SimArena::purge`), so no purge
    /// reaches this; a page mapped again would be one of its runs.
    pub fn purge(runs: &[(u64, u64)]) -> usize {
        assert!(runs.is_empty(), "the arena model held a run");
        0
    }
    pub fn map_at(_: &Allocation, _: u64, _: u64, _: impl FnMut(u64) -> u64, _: Ctx) -> Result<(), AllocError> {
        unreachable!("the arena model has no held run to map again")
    }
    pub fn flush(_: WindowId) -> usize {
        step();
        let pending = PENDING.swap(0, Ordering::SeqCst);
        FREE.fetch_add(pending, Ordering::SeqCst);
        step();
        pending as usize
    }
}

mod frame_allocator {
    use super::*;
    pub struct MemoryStats(u64);
    impl MemoryStats {
        pub fn free_kb(&self) -> u64 {
            self.0
        }
    }
    /// MemFree, recorded against the calling release's epoch.
    pub fn memory_stats() -> MemoryStats {
        step();
        let free = FREE.load(Ordering::SeqCst);
        let other = OTHER.load(Ordering::SeqCst);
        let epoch = EPOCH.with(Cell::get);
        MEASURED.lock().unwrap().as_mut().unwrap().insert(epoch, (free, other));
        step();
        MemoryStats(free as u64 * 4)
    }
}

mod kmem {
    use super::*;
    pub fn note_heap_frames(_: isize) {
        step();
    }
    pub struct Stats;
    impl Stats {
        pub fn refuse(&self, _: Ctx) -> AllocError {
            AllocError::Refused
        }
    }
    pub static STATS: Stats = Stats;
    // The slab classes' reading stamp (DEV-158(2)(a)): no slab layer here, so the
    // stamp is always taken and no slab page moves.
    pub fn release_slab_stamp_begin() -> u64 {
        0
    }
    pub fn stamp_slab_classes(_epoch: u64) -> bool {
        true
    }
    pub fn slab_pages_settled(_begin: u64, _wait: impl FnMut() -> bool) -> bool {
        true
    }
}

mod span_arena {
    use super::*;
    pub unsafe fn owner<T>(_: NonNull<u8>) -> usize {
        0
    }
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

fn local_arena() -> usize {
    0
}

fn arena_ids() -> impl Iterator<Item = usize> {
    0..1
}

struct SimSpan {
    base: u64,
    token: Allocation,
    used: usize,
    kept: bool,
}

/// One span arena: spans by base, bytes per span, one kept empty span.
pub struct SimArena {
    spans: Vec<SimSpan>,
}

impl SimArena {
    pub fn allocate(&mut self, layout: Layout) -> Result<NonNull<u8>, Miss> {
        let span = self.spans.iter_mut().find(|span| SPAN_BYTES - 4096 - span.used >= layout.size()).ok_or(Miss::NeedSpan)?;
        let at = span.base + 4096 + span.used as u64;
        span.used += layout.size();
        span.kept = false;
        Ok(NonNull::new(at as *mut u8).unwrap())
    }
    pub unsafe fn adopt(&mut self, base: NonNull<u8>, token: Allocation, layout: Layout) -> Result<NonNull<u8>, Unmapped<Allocation>> {
        let base = base.as_ptr() as u64;
        self.spans.push(SimSpan { base, token, used: layout.size(), kept: false });
        Ok(NonNull::new((base + 4096) as *mut u8).unwrap())
    }
    pub unsafe fn free(&mut self, ptr: NonNull<u8>, size: usize) -> Result<Option<Unmapped<Allocation>>, Mismatch> {
        let base = ptr.as_ptr() as u64 & !(SPAN_BYTES as u64 - 1);
        let at = self.spans.iter().position(|span| span.base == base).expect("a free of a block in no span");
        self.spans[at].used -= size;
        if self.spans[at].used != 0 {
            return Ok(None);
        }
        if !self.spans.iter().any(|span| span.kept) {
            self.spans[at].kept = true;
            return Ok(None);
        }
        let span = self.spans.remove(at);
        Ok(Some(Unmapped { base: NonNull::new(span.base as *mut u8).unwrap(), token: span.token, unmapped_pages: 0 }))
    }
    pub fn take_retained(&mut self) -> Option<Unmapped<Allocation>> {
        let at = self.spans.iter().position(|span| span.kept)?;
        let span = self.spans.remove(at);
        Some(Unmapped { base: NonNull::new(span.base as *mut u8).unwrap(), token: span.token, unmapped_pages: 0 })
    }
    pub unsafe fn restore(&mut self, span: Unmapped<Allocation>) {
        let kept = !self.spans.iter().any(|span| span.kept);
        self.spans.push(SimSpan { base: span.base.as_ptr() as u64, token: span.token, used: 0, kept });
    }
    pub fn release_retained(&mut self, unmap: impl FnOnce(Unmapped<Allocation>) -> Result<(), Unmapped<Allocation>>) -> bool {
        let Some(span) = self.take_retained() else { return true };
        match unmap(span) {
            Ok(()) => true,
            Err(span) => {
                unsafe { self.restore(span) };
                false
            }
        }
    }
    pub fn spans(&self) -> usize {
        self.spans.len()
    }
    pub fn used_bytes(&self) -> usize {
        self.spans.iter().map(|span| span.used).sum()
    }
    pub fn has_retained(&self) -> bool {
        self.spans.iter().any(|span| span.kept)
    }
    pub fn slack_pages(&self) -> usize {
        self.spans() * 512 - self.block_bytes().div_ceil(4096)
    }
    /// The model's spans are mapped whole: it never holds a run, so its
    /// block bytes are its used bytes and no page is held.
    pub fn block_bytes(&self) -> usize {
        self.used_bytes()
    }
    pub fn held_pages(&self) -> usize {
        0
    }
    pub fn recommitted_pages(&self) -> usize {
        0
    }
    pub fn purge(&mut self, _: usize, _: usize, _: impl FnMut(&Allocation, usize, usize)) -> usize {
        0
    }
    /// `SpanArena::reading_keep` bounds what `purge` keeps; the model's
    /// purge holds no run whatever it keeps, so the bound is `most`.
    pub fn reading_keep(&self, most: usize) -> usize {
        most
    }
    /// `SpanArena::note_reading` feeds only the next `reading_keep`.
    pub fn note_reading(&mut self) {}
    pub fn recommit_pages(&self, _: Layout) -> Option<usize> {
        None
    }
    pub fn recommit(&mut self, _: Layout, _: usize, _: impl FnOnce(&Allocation, usize, usize) -> bool) -> Option<usize> {
        None
    }
}

type SpanArena = SimArena;

/// The cache residency stamp a release takes with its free count: no
/// kernel VA tables or cache workers here, so it is constant and taken.
fn cache_stamp() -> Option<((u64, u64), (u64, u64))> {
    Some(((0, 0), (0, 0)))
}

struct Locked {
    arena: SimArena,
    released: Released,
}

struct ArenaCell(UnsafeCell<Option<Locked>>);
unsafe impl Sync for ArenaCell {}
static ARENA: ArenaCell = ArenaCell(UnsafeCell::new(None));
/// The arena lock's holder plus one; 0 when free.
static HOLDER: std_atomic::AtomicUsize = std_atomic::AtomicUsize::new(0);

fn with_locked<R>(_: usize, wait: bool, f: impl FnOnce(&mut Locked) -> R) -> Option<R> {
    step();
    let me = sched::me().wrapping_add(1);
    while HOLDER.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        if !wait {
            return None;
        }
        sched::block();
    }
    // SAFETY: the modelled lock is held, and one thread runs at a time.
    let result = f(unsafe { (*ARENA.0.get()).as_mut().unwrap() });
    HOLDER.store(0, Ordering::SeqCst);
    step();
    Some(result)
}

fn with_arena<R>(id: usize, wait: bool, f: impl FnOnce(&mut SimArena) -> R) -> Option<R> {
    with_locked(id, wait, |locked| f(&mut locked.arena))
}

fn arena_shape(id: usize) -> (usize, bool, usize, usize, usize) {
    with_arena(id, true, |arena| (arena.spans(), arena.has_retained(), arena.used_bytes(), arena.held_pages(), arena.recommitted_pages()))
        .unwrap_or((0, false, 0, 0, 0))
}

// ---- large.rs

@@CONSTS@@

@@STATICS@@

@@RELEASED@@

@@GUARDS@@

@@FUNCTIONS@@

fn reset_statics() {
@@RESET@@
}

// ---- Scenarios

const BLOCK: usize = 300 << 10;
const FRAMES: i64 = 100_000;

fn block() -> Layout {
    Layout::from_size_align(BLOCK, 4096).unwrap()
}

/// A world of `FRAMES` free frames less the arena's spans, the arena holding
/// one span per `used` entry (a 0 is its kept empty span).
fn setup(used: &[usize]) -> i64 {
    reset_statics();
    HOLDER.store(0, Ordering::SeqCst);
    PENDING.store(0, Ordering::SeqCst);
    OTHER.store(0, Ordering::SeqCst);
    NEXT_BASE.store(0x4000_0000, Ordering::SeqCst);
    *MEASURED.lock().unwrap() = Some(HashMap::new());
    let mut spans = Vec::new();
    for &bytes in used {
        let base = NEXT_BASE.fetch_add(SPAN_BYTES as u64, Ordering::SeqCst);
        spans.push(SimSpan { base, token: Allocation { start: base }, used: bytes, kept: bytes == 0 });
    }
    FREE.store(FRAMES - SPAN_PAGES * used.len() as i64, Ordering::SeqCst);
    // SAFETY: no thread runs.
    unsafe {
        *ARENA.0.get() = Some(Locked { arena: SimArena { spans }, released: Released { epoch: 0, spans: 0, used: 0, slack: 0 } });
    }
    FRAMES
}

/// Every frame, wherever it is now.
fn frames_now() -> i64 {
    let spans = unsafe { (*ARENA.0.get()).as_ref().unwrap().arena.spans() } as i64;
    FREE.load(Ordering::SeqCst) + PENDING.load(Ordering::SeqCst) + OTHER.load(Ordering::SeqCst) + SPAN_PAGES * spans
}

fn field(words: &[&str], key: &str) -> u64 {
    words.iter().find_map(|word| word.strip_prefix(key)?.strip_prefix('=')?.parse().ok()).unwrap()
}

/// The record as the runner reads it: the free count and the stamped spans,
/// or None when `release_stamp` would refuse it.
fn accepted() -> Option<(u64, u64, u64)> {
    let mut out = String::new();
    write_stats(&mut out).unwrap();
    let mut release = None;
    let mut rows = Vec::new();
    for line in out.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.split_first() {
            Some((&"span_release", rest)) => release = Some((field(rest, "last"), field(rest, "complete"), field(rest, "free_pages"))),
            Some((row, rest)) if row.starts_with("span_slack_") => rows.push((field(rest, "epoch"), field(rest, "spans"))),
            _ => {}
        }
    }
    let (last, complete, free) = release.expect("write_stats printed no span_release row");
    if last != complete || complete == 0 || rows.iter().any(|&(epoch, _)| epoch != complete) {
        return None;
    }
    Some((complete, free, rows.iter().map(|&(_, spans)| spans).sum()))
}

/// The record, if the runner accepts it, is one release's measurement and
/// accounts for every frame.
fn check_record(total: i64, what: &str) -> bool {
    let Some((epoch, free, spans)) = accepted() else { return false };
    let measured = MEASURED.lock().unwrap().as_ref().unwrap().get(&epoch).copied();
    let (measured_free, other) = measured.unwrap_or_else(|| panic!("{what}: epoch {epoch} published a free count it never measured"));
    assert_eq!(
        free as i64, measured_free,
        "{what}: the record pairs epoch {epoch} and its arena rows with a free count {free}, but that release measured {measured_free}"
    );
    let counted = free as i64 + other + SPAN_PAGES * spans as i64;
    assert_eq!(
        counted, total,
        "{what}: an accepted record's free count {free} and {spans} stamped spans account for {counted} of {total} frames \
         ({} pages a span operation on the other CPU held outside the stamps)",
        total - counted
    );
    true
}

fn release() {
    release_kept_spans();
}

/// Run `bodies` under every two-switch schedule from `used`, and check each
/// record, then the controls: each order run one after the other.
fn explore(what: &str, used: &[usize], bodies: [fn(); 2]) {
    let mut most = [0; 2];
    for first in 0..2 {
        let second = 1 - first;
        let total = setup(used);
        sched::run(vec![(first, sched::FOREVER), (second, sched::FOREVER)], bodies);
        assert_eq!(frames_now(), total, "{what}: the model lost frames");
        assert!(check_record(total, what), "{what}: a release run alone, thread {first} first, was not accepted");
        let steps = sched::steps();
        most = [most[0].max(steps[0]), most[1].max(steps[1])];
    }
    let mut runs = 0;
    for first in 0..2 {
        for a in 0..=most[first] + 1 {
            for b in 0..=most[1 - first] + 1 {
                let total = setup(used);
                sched::run(vec![(first, a), (1 - first, b), (first, sched::FOREVER), (1 - first, sched::FOREVER)], bodies);
                assert_eq!(frames_now(), total, "{what}: the model lost frames");
                check_record(total, &format!("{what}, thread {first} for {a} points, then {b}"));
                runs += 1;
            }
        }
    }
    assert!(runs > 0);
}

#[test]
fn a_span_mapped_during_a_release_is_never_in_its_record() {
    explore("span map", &[], [|| { unsafe { span_allocate(block(), Ctx::Normal) }.unwrap(); }, release]);
}

#[test]
fn a_span_unmapped_during_a_release_is_never_in_its_record() {
    explore("span unmap", &[BLOCK, 0], [|| unsafe { span_free(NonNull::new((0x4000_0000u64 + 4096) as *mut u8).unwrap(), block()) }, release]);
}

#[test]
fn a_drain_during_a_release_is_never_in_its_record() {
    explore("drain", &[BLOCK, 0], [|| { drain_retained(); }, release]);
}

#[test]
fn overlapping_releases_publish_one_release_s_record() {
    explore("two releases", &[BLOCK], [release, || {
        step();
        FREE.fetch_sub(7, Ordering::SeqCst);
        OTHER.fetch_add(7, Ordering::SeqCst);
        step();
        release();
    }]);
}
'''

harness = (harness.replace("@@CONSTS@@", consts)
           .replace("@@STATICS@@", declared)
           .replace("@@RELEASED@@", released)
           .replace("@@GUARDS@@", "\n\n".join(guards))
           .replace("@@FUNCTIONS@@", functions)
           .replace("@@RESET@@", reset))

with tempfile.TemporaryDirectory(prefix="breenix-span-release-") as tmp:
    test = Path(tmp) / "span_release.rs"
    test.write_text(harness)
    binary = Path(tmp) / "span_release"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    sys.exit(subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode)
