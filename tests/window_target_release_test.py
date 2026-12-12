#!/usr/bin/env python3
"""DEV-141(2)(5): a window buffer's frames are free once its last holder lets it go.

Phase 2's breengel windows/capture-across-destroy read "after 20 windows of 2 MiB
were destroyed under captures, 2068 kB fewer are free; the buffers are freed when
the copy ends (docs/gui/breengel.md section 17.3)". 2068 kB is one 512x512
two-buffer window. A1's census boots read 2072, 1040 and 2128 kB for the same
case: the last window's buffers, whole or in part, still held when the case reads
MemFree, and back by the suite's after-reading.

The cause, in the code: a window buffer is a GPU target (`Target`,
kernel/src/gpu/window_targets.rs). Its `Drop` ends the window's hold on the core
resource, and the core queues the device's RESOURCE_UNREF, whose request keeps
the backing frames until the device answers and `kgpu` reaps the answer. The
receipt of that unref was discarded, so DESTROY, and a capture whose pin was the
last holder, returned with the frames still held.

This test compiles the production retirement code (`Target`'s release path from
window_targets.rs; `destroy_resource`, `Core::unhold`, `free_if_unused`,
`retire_if_unused` and `queue_retirement` from gpu/mod.rs) against a stand-in
core whose device answers only when a waiter polls it, as `wait_for` does. It
lets go of a window's buffers the way the window layer lets go of its last
reference (`window_targets::release` when the tree has it, otherwise by dropping
the reference, which is what DESTROY and a capture's pin did), and requires the
backing frames to be free when that returns, in three orders: no other holder; a
capture's pin let go of after DESTROY; device work still holding the resource
when DESTROY lets go. A control: a holder that is not the last one does not free
the frames under the capture still copying them.

The review of 450cfad8f added three cases:
  - a capture whose copy ends while DESTROY, having taken the window out of the
    registry, still holds the buffer's reference to unmap it. The capture is
    then not the last holder, and must still return only once the frames are
    free (a second thread plays DESTROY, which lets go once the capture has
    finished or is waiting);
  - a caught signal pending through the wait: the wait goes on until the frames
    are free, so the operation never reports success with them held; a kill
    ends it;
  - a device whose reset failed, which keeps every receipt for DMA safety: the
    wait ends with EIO instead of never ending.

The review of 9593f4c20 added:
  - a capture whose copy ends while DESTROY unmaps, with a second capture
    still copying the same buffer and not ending: the first capture waits for
    DESTROY to let go, not for the second capture, whose copy to user memory no
    GPU watchdog bounds. The second, the last holder, frees the frames itself.
  - a faithful stand-in for a failed reset: it refuses to queue a request while
    the device is wedged, as `Core::can_queue` does, and compiles production's
    `Core::unsendable`, which keeps the request and its backing. The two
    wedged-device cases then reach the retirement production takes there.

A source check requires DESTROY, CAPTURE, RESIZE and RELEASE_REMNANT
(kernel/src/window/ops.rs) to let go through that path, and DESTROY, RESIZE
and RELEASE_REMNANT to mark the buffers let go while they hold the registry.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

from gpu_core_source import gpu_core_source

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    """The item that starts at `marker`, through its closing brace."""
    start = source.index(marker)
    brace = source.index("{", start)
    depth, pos = 1, brace + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


def function(source, name):
    return block(source, "fn " + name + "(")


targets_rs = (ROOT / "kernel/src/gpu/window_targets.rs").read_text()
gpu_rs = gpu_core_source()
ops_rs = (ROOT / "kernel/src/window/ops.rs").read_text()
present_rs = (ROOT / "kernel/src/window/present.rs").read_text()

# The window layer's ways of letting go of a buffer reference: the release path
# when the tree has one, else a plain drop (what the old tree did).
has_release = "pub fn release(" in targets_rs
target_items = [block(targets_rs, "pub struct Target {"), block(targets_rs, "impl Drop for Target {"),
                block(targets_rs, "struct Context {")]
if "struct Retire {" in targets_rs:
    derive = re.search(r"(#\[derive\([^)]*\)\]\s*)struct Retire \{", targets_rs)
    target_items.append((derive.group(1) if derive else "") + block(targets_rs, "struct Retire {"))
    target_items += re.findall(r"^const (?:NOT_ENDED|NO_RECEIPT): u64 = [^;]+;", targets_rs, re.M)
methods = [function(targets_rs, name) for name in ["end", "let_go"] if "fn " + name + "(" in targets_rs]
if methods:
    target_items.append("impl Target {\n" + "\n".join(methods) + "\n}")
if has_release:
    target_items.append(function(targets_rs, "release"))
    for helper in ["wait_receipts", "wait_freed", "finish_read"]:
        if "fn " + helper + "(" in targets_rs:
            target_items.append(function(targets_rs, helper))
# What a capture does with its pin's reference when the copy ends.
has_finish_read = "fn finish_read(" in targets_rs
# Whether the release path reports how its wait ended.
release_reports = has_release and "-> Result<" in function(targets_rs, "release").split("{", 1)[0]
core_fns = [function(gpu_rs, name) for name in
            ["unhold", "free_if_unused", "retire_if_unused", "queue_retirement", "unsendable"]]
destroy = function(gpu_rs, "destroy_resource")

# The 4 operations that let go of a window buffer they owned must use the path.
SITES = {
    "destroy": (ops_rs, "pub fn destroy("),
    "capture": (ops_rs, "pub fn capture("),
    "resize": (ops_rs, "pub fn resize("),
    "release_remnant": (ops_rs, "pub fn release_remnant("),
}
missing = []
for name, (source, marker) in SITES.items():
    body = block(source, marker)
    if not re.search(r"window_targets::release\(|\brelease_targets\(|\.finish\(\)", body):
        missing.append(name)
pin_finish = "fn finish(" in present_rs and "window_targets::finish_read(" in block(present_rs, "impl Pin {")
if "capture" not in missing and not pin_finish:
    missing.append("capture (Pin::finish through window_targets::finish_read)")
# The window lets go of its buffers where it holds the registry, so a capture that ends
# while the operation still unmaps them knows to wait.
unmarked = []
for name in ["destroy", "resize", "release_remnant"]:
    source, marker = SITES[name]
    if ".let_go()" not in block(source, marker):
        unmarked.append(name)

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs, unused_parens)]
extern crate alloc;
use alloc::sync::Arc;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

/// Frames of every live stand-in backing.
static FRAMES: AtomicI64 = AtomicI64::new(0);
static POLLS: AtomicUsize = AtomicUsize::new(0);
/// A caught signal, or a kill, pending for the waiting thread.
static CAUGHT: AtomicBool = AtomicBool::new(false);
static KILLED: AtomicBool = AtomicBool::new(false);
const EINTR: i64 = 4;
const EIO: i64 = 5;
mod syscall {
    pub fn fatal_signal_pending() -> bool { super::KILLED.load(super::Ordering::SeqCst) }
}

pub struct Pages(i64);
impl Pages {
    fn new(frames: i64) -> Arc<Pages> { FRAMES.fetch_add(frames, Ordering::SeqCst); Arc::new(Pages(frames)) }
}
impl Drop for Pages {
    fn drop(&mut self) { FRAMES.fetch_sub(self.0, Ordering::SeqCst); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag { Sync(u64), Background }
/// A device request: what it keeps until the device answers.
pub struct Request { tag: Tag, keep: Option<Arc<Pages>> }
impl Request { fn tag(&self) -> Tag { self.tag } }
pub struct Retirement;
impl Retirement {
    fn resource(self, serial: u64, _id: u32, pages: Arc<Pages>) -> Request { Request { tag: Tag::Sync(serial), keep: Some(pages) } }
}
mod dev {
    pub fn backend() -> u32 { 0 }
    pub fn resource_unref(tag: super::Tag, _id: u32, pages: Option<alloc::sync::Arc<super::Pages>>) -> Option<super::Request> {
        Some(super::Request { tag, keep: pages })
    }
}
mod abi { pub mod backend { pub const GK208: u32 = 3; } }
static GPU_RESOURCES: AtomicI64 = AtomicI64::new(0);
fn gauge(g: &AtomicI64, n: i64) { g.fetch_add(n, Ordering::SeqCst); }
fn notify() {}

/// The core's sorted maps, by the calls the production code makes.
pub struct Rows<K, V>(BTreeMap<K, V>);
impl<K: Ord, V> Rows<K, V> {
    fn new() -> Self { Rows(BTreeMap::new()) }
    fn get(&self, k: &K) -> Option<&V> { self.0.get(k) }
    fn get_mut(&mut self, k: &K) -> Option<&mut V> { self.0.get_mut(k) }
    fn remove(&mut self, k: &K) -> Option<V> { self.0.remove(k) }
    fn contains_key(&self, k: &K) -> bool { self.0.contains_key(k) }
    fn insert_reserved(&mut self, k: K, v: V) -> Option<V> { self.0.insert(k, v) }
}

pub struct Res {
    dropped: bool, holds: u32, writers: u32, reading: bool, cpu_reading: bool, lost: bool,
    window_owner_hold: bool, epoch: u64, backing: Arc<Pages>, unref: Option<(u64, Retirement)>,
}
pub struct Proc { resources: Rows<u64, u32> }
pub struct Core {
    resources: Rows<u32, Res>, procs: Rows<u64, Proc>, syncs: Rows<u64, ()>,
    retirement_slots: usize, backlog: VecDeque<(u64, Request)>, epoch: u64, next_serial: u64,
    /// Resources a submission in flight holds; its completion ends the hold.
    in_flight: Vec<u32>,
    /// A reset that did not complete: the device may still use what it was given, so
    /// nothing it holds is answered or released.
    wedged: Option<()>,
    /// Checks the device lets pass before it answers.
    slow: u32,
}
impl Core {
    /// As production: no device to queue for while a reset that failed keeps it out (`wedged`).
    fn can_queue(&self, _req: &Request) -> bool { self.wedged.is_none() }
    fn flush(&mut self) {}
    fn background_in(&mut self, epoch: u64, mut req: Request) -> Option<u64> {
        self.next_serial += 1;
        let serial = self.next_serial;
        req.tag = Tag::Sync(serial);
        self.syncs.insert_reserved(serial, ());
        self.backlog.push_back((epoch, req));
        Some(serial)
    }
    @@CORE_FNS@@
    /// The device answers what it holds; `kgpu` reaps it: a submission's holds end, and an
    /// answered request is dropped (its kept backing with it) before its receipt goes.
    fn device_answers(&mut self) {
        if self.wedged.is_some() {
            return;
        }
        if self.slow > 0 {
            self.slow -= 1;
            return;
        }
        for id in core::mem::take(&mut self.in_flight) {
            self.unhold(id);
        }
        while let Some((_, req)) = self.backlog.pop_front() {
            let tag = req.tag;
            drop(req);
            if let Tag::Sync(serial) = tag { self.syncs.remove(&serial); }
        }
    }
}

static CORE: Mutex<Option<Core>> = Mutex::new(None);
fn with_core<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    CORE.lock().unwrap().as_mut().map(f)
}
pub enum Stop { Timeout, Interrupted }
/// As production `wait_for`: each check first takes the device's completions, and an
/// interruptible wait ends on a caught signal or a kill (`check_signals_for_wait`). Between
/// checks the thread yields, so another holder can run.
fn wait_for<T>(_deadline: Option<u64>, interruptible: bool, mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    for _ in 0..200_000 {
        POLLS.fetch_add(1, Ordering::SeqCst);
        if let Some(found) = with_core(|c| { c.device_answers(); f(c) }).flatten() { return Ok(found); }
        if interruptible && (CAUGHT.load(Ordering::SeqCst) || KILLED.load(Ordering::SeqCst)) {
            return Err(Stop::Interrupted);
        }
        std::thread::yield_now();
    }
    panic!("a wait never ended");
}

@@DESTROY@@

@@TARGET@@

const OWNER: u64 = 7;
/// A two-buffer 512x512 window's buffers: 256 frames each, the window's hold taken, a
/// receipt reserved at creation as `console::resource_with` does.
/// Returns the frames live before the window, on a fresh core: an earlier test's core, with
/// whatever its device never answered, is gone.
fn window() -> (i64, [Arc<Target>; 2]) {
    let old = CORE.lock().unwrap().take();
    drop(old);
    let base = frames();
    CAUGHT.store(false, Ordering::SeqCst);
    KILLED.store(false, Ordering::SeqCst);
    *CORE.lock().unwrap() = Some(Core {
        resources: Rows::new(), procs: Rows::new(), syncs: Rows::new(), retirement_slots: 0,
        backlog: VecDeque::new(), epoch: 1, next_serial: 100, in_flight: Vec::new(), wedged: None, slow: 0,
    });
    let context = Arc::new(Context { owner: OWNER, handle: 1, id: 1 });
    let made = [1u32, 2].map(|id| {
        let target = with_core(|c| {
            let serial = c.next_serial + 1;
            c.next_serial = serial;
            c.syncs.insert_reserved(serial, ());
            c.retirement_slots += 1;
            c.resources.insert_reserved(id, Res {
                dropped: false, holds: 1, writers: 0, reading: false, cpu_reading: false, lost: false,
                window_owner_hold: true, epoch: 1, backing: Pages::new(256), unref: Some((serial, Retirement)),
            });
            if c.procs.get(&OWNER).is_none() { c.procs.insert_reserved(OWNER, Proc { resources: Rows::new() }); }
            c.procs.get_mut(&OWNER).unwrap().resources.insert_reserved(id as u64 + 40, id);
        });
        make_target(context.clone(), id, id as u64 + 40)
    });
    (base, made)
}

/// What the window layer does with a reference it lets go of; the error its wait ended
/// with, if the path reports one.
fn let_go(target: Arc<Target>) -> Option<i64> {
    @@LET_GO@@
}

/// What a capture does with its pin's reference once the copy ends.
fn finish(target: Arc<Target>) -> Option<i64> {
    @@FINISH@@
}

/// The window takes the buffer out of its registry (DESTROY, RESIZE, RELEASE_REMNANT).
fn mark_let_go(target: &Target) {
    @@MARK@@
}

fn frames() -> i64 { FRAMES.load(Ordering::SeqCst) }

#[test]
fn destroy_with_no_other_holder_frees_the_frames() {
    let (before, [a, b]) = window();
    assert_eq!(frames() - before, 512);
    let_go(a);
    let_go(b);
    let held = frames() - before;
    assert_eq!(held, 0, "DESTROY returned with {held} frames of its buffers still held (the device's unref unanswered)");
}

#[test]
fn a_capture_finishing_after_destroy_frees_the_frames() {
    let (before, [a, b]) = window();
    let pinned = a.clone();
    // DESTROY lets go of both buffers while the capture's pin still copies buffer a.
    mark_let_go(&a);
    mark_let_go(&b);
    let_go(a);
    let_go(b);
    assert_eq!(frames() - before, 256, "DESTROY freed the buffer a capture was still copying, or kept the other");
    // The copy ends.
    finish(pinned);
    let held = frames() - before;
    assert_eq!(held, 0, "the capture returned with {held} frames of the destroyed window's buffer still held");
}

#[test]
fn destroy_while_device_work_holds_a_buffer_frees_it_once_that_work_ends() {
    let (before, [a, b]) = window();
    with_core(|c| { c.resources.get_mut(&1).unwrap().holds += 1; c.in_flight.push(1); });
    let_go(a);
    let_go(b);
    let held = frames() - before;
    assert_eq!(held, 0, "DESTROY returned with {held} frames held; the device work holding a buffer had ended");
}

#[test]
fn control_the_device_answer_is_what_frees_the_frames() {
    let (before, [a, b]) = window();
    drop(a);
    drop(b);
    with_core(|c| c.device_answers());
    assert_eq!(frames() - before, 0, "the stand-in device does not free what it answers");
}

#[test]
fn a_capture_finishing_while_destroy_still_unmaps_waits_for_the_frames() {
    let (before, [a, b]) = window();
    let pinned = a.clone();
    // DESTROY took the window out of the registry and is unmapping its buffers: it still
    // holds both references when the capture's copy of buffer a ends.
    mark_let_go(&a);
    mark_let_go(&b);
    let polls = POLLS.load(Ordering::SeqCst);
    let capture = std::thread::spawn(move || {
        finish(pinned);
        frames() - before
    });
    // DESTROY's unmapping ends once the capture has returned or is waiting.
    while !capture.is_finished() && POLLS.load(Ordering::SeqCst) == polls {
        std::thread::yield_now();
    }
    let_go(a);
    let held = capture.join().unwrap();
    assert_eq!(held, 256, "the capture returned with {} frames of buffer a still held; only buffer b's 256 are \
        DESTROY's still", held);
    let_go(b);
    assert_eq!(frames() - before, 0, "DESTROY returned with buffer b's frames held");
}

#[test]
fn a_capture_does_not_wait_for_another_reader_still_copying() {
    let (before, [a, b]) = window();
    let first = a.clone();
    // A second capture still copies buffer a, and does not end during this test: its copy to
    // user memory has no device bound for the GPU watchdog to end.
    let second = a.clone();
    mark_let_go(&a);
    mark_let_go(&b);
    let polls = POLLS.load(Ordering::SeqCst);
    // The first capture's copy ends while DESTROY still unmaps the buffers.
    let capture = std::thread::spawn(move || finish(first));
    while !capture.is_finished() && POLLS.load(Ordering::SeqCst) == polls {
        std::thread::yield_now();
    }
    // DESTROY lets go: the second capture is now the last holder of buffer a.
    let_go(a);
    let_go(b);
    let ended = capture.join();
    assert!(ended.is_ok(), "the first capture waited, with no bound, for a second capture that had not ended");
    assert_eq!(frames() - before, 256, "only buffer a's frames stay, with the capture still copying it");
    // The second capture ends: it is the last holder, and frees the frames before it returns.
    finish(second);
    let held = frames() - before;
    assert_eq!(held, 0, "the last capture returned with {held} frames held");
}

#[test]
fn a_caught_signal_does_not_end_the_wait_with_the_frames_held() {
    let (before, [a, b]) = window();
    // The signal is pending before the device answers each unref.
    CAUGHT.store(true, Ordering::SeqCst);
    with_core(|c| c.slow = 3);
    let ended = [let_go(a), { with_core(|c| c.slow = 3); let_go(b) }];
    let held = frames() - before;
    assert_eq!(held, 0, "with a caught signal pending, DESTROY returned ({ended:?}) with {held} frames still held");
}

#[test]
fn a_kill_ends_the_wait() {
    let (before, [a, b]) = window();
    // The device answers nothing; only the kill can end the wait.
    with_core(|c| c.wedged = Some(()));
    KILLED.store(true, Ordering::SeqCst);
    let ended = let_go(a);
    let_go(b);
    assert!(ended.is_some() || frames() - before == 0, "a killed waiter's release reported success with frames held");
}

#[test]
fn a_failed_reset_ends_the_wait_with_eio_and_keeps_the_frames() {
    let (before, [a, b]) = window();
    // The reset did not complete: every receipt stays for DMA safety, and nothing is answered.
    with_core(|c| c.wedged = Some(()));
    let ended = [let_go(a), let_go(b)];
    assert_eq!(ended, [Some(EIO), Some(EIO)], "a release on a device whose reset failed must end with EIO");
    assert_eq!(frames() - before, 512, "frames a wedged device may still use were freed");
}
'''

target_src = "\n\n".join(target_items)
# The test makes targets without a device: the production constructor talks to it.
fields = re.findall(r"^\s*(\w+):", block(targets_rs, "pub struct Target {"), re.M)
init = ", ".join(
    {"context": "context", "id": "id", "handle": "handle", "width": "width: 512", "height": "height: 512",
     "bytes": "bytes: 1 << 20"}.get(f, f + ": Default::default()") for f in fields)
target_src += "\nfn make_target(context: Arc<Context>, id: u32, handle: u64) -> Arc<Target> {\n    Arc::new(Target { " + init + " })\n}\n"

call = "release([target])" if has_release else "drop(target)"
if has_release and "targets: impl IntoIterator" not in function(targets_rs, "release"):
    call = "release(target)"
let_go = (call + ".err().map(|e| e as i64)") if release_reports else ("{ " + call + "; None }")
# Before finish_read, a capture let go of its pin's reference the way DESTROY did.
finish = "finish_read(target).err().map(|e| e as i64)" if has_finish_read else let_go
mark = "target.let_go();" if "fn let_go(" in targets_rs else "let _ = target;"
harness = (harness.replace("@@CORE_FNS@@", "\n".join(core_fns))
           .replace("@@DESTROY@@", destroy)
           .replace("@@TARGET@@", target_src)
           .replace("@@LET_GO@@", let_go)
           .replace("@@FINISH@@", finish)
           .replace("@@MARK@@", mark))

with tempfile.TemporaryDirectory(prefix="breenix-window-release-") as tmp:
    test = Path(tmp) / "window_release.rs"
    test.write_text(harness)
    binary = Path(tmp) / "window_release"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

if missing:
    print("FAIL: these window operations let go of a buffer without waiting for its frames "
          "(no window_targets::release): " + ", ".join(missing))
if unmarked:
    print("FAIL: these window operations take buffers out of the registry without marking them let go "
          "(no .let_go()), so a capture ending meanwhile does not wait: " + ", ".join(unmarked))
sys.exit(1 if behavior or missing or unmarked else 0)
