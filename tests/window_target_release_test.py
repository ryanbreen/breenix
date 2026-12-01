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

A source check requires DESTROY, CAPTURE, RESIZE and RELEASE_REMNANT
(kernel/src/window/ops.rs) to let go through that path.

Run with the repository's toolchain (rust-toolchain.toml): rustc --test.
"""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile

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
gpu_rs = (ROOT / "kernel/src/gpu/mod.rs").read_text()
ops_rs = (ROOT / "kernel/src/window/ops.rs").read_text()
present_rs = (ROOT / "kernel/src/window/present.rs").read_text()

# The window layer's ways of letting go of a buffer reference: the release path
# when the tree has one, else a plain drop (what the old tree did).
has_release = "pub fn release(" in targets_rs
target_items = [block(targets_rs, "pub struct Target {"), block(targets_rs, "impl Drop for Target {"),
                block(targets_rs, "struct Context {")]
if "fn end(" in targets_rs:
    target_items.append("impl Target {\n" + function(targets_rs, "end") + "\n}")
if has_release:
    target_items.append(function(targets_rs, "release").replace("pub fn release(", "pub fn release(", 1))
    if "fn wait_receipts(" in targets_rs:
        target_items.append(function(targets_rs, "wait_receipts"))
core_fns = [function(gpu_rs, name) for name in ["unhold", "free_if_unused", "retire_if_unused", "queue_retirement"]]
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
pin_finish = "fn finish(" in present_rs and "window_targets::release(" in block(present_rs, "impl Pin {")
if "capture" not in missing and not pin_finish:
    missing.append("capture (Pin::finish)")

harness = r'''
#![allow(dead_code, unused_imports, unused_variables, unused_mut, unexpected_cfgs, unused_parens)]
extern crate alloc;
use alloc::sync::Arc;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

/// Frames of every live stand-in backing.
static FRAMES: AtomicI64 = AtomicI64::new(0);
static POLLS: AtomicUsize = AtomicUsize::new(0);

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
    fn release_spare(&mut self) {}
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
}
impl Core {
    fn can_queue(&self, _req: &Request) -> bool { true }
    fn unsendable(&mut self, _req: Request) { panic!("the stand-in device takes every request") }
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
/// As production `wait_for`: each check first takes the device's completions.
fn wait_for<T>(_deadline: Option<u64>, _interruptible: bool, mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    for _ in 0..64 {
        POLLS.fetch_add(1, Ordering::SeqCst);
        if let Some(found) = with_core(|c| { c.device_answers(); f(c) }).flatten() { return Ok(found); }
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
    *CORE.lock().unwrap() = Some(Core {
        resources: Rows::new(), procs: Rows::new(), syncs: Rows::new(), retirement_slots: 0,
        backlog: VecDeque::new(), epoch: 1, next_serial: 100, in_flight: Vec::new(),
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

/// What the window layer does with a reference it lets go of.
fn let_go(target: Arc<Target>) {
    @@LET_GO@@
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
    let_go(a);
    let_go(b);
    assert_eq!(frames() - before, 256, "DESTROY freed the buffer a capture was still copying, or kept the other");
    // The copy ends.
    let_go(pinned);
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
'''

target_src = "\n\n".join(target_items)
# The test makes targets without a device: the production constructor talks to it.
fields = re.findall(r"^\s*(\w+):", block(targets_rs, "pub struct Target {"), re.M)
init = ", ".join(
    {"context": "context", "id": "id", "handle": "handle", "width": "width: 512", "height": "height: 512",
     "bytes": "bytes: 1 << 20"}.get(f, f + ": Default::default()") for f in fields)
target_src += "\nfn make_target(context: Arc<Context>, id: u32, handle: u64) -> Arc<Target> {\n    Arc::new(Target { " + init + " })\n}\n"

let_go = "release([target]);" if has_release else "drop(target);"
if has_release and "targets: impl IntoIterator" not in function(targets_rs, "release"):
    let_go = "release(target);"
harness = (harness.replace("@@CORE_FNS@@", "\n".join(core_fns))
           .replace("@@DESTROY@@", destroy)
           .replace("@@TARGET@@", target_src)
           .replace("@@LET_GO@@", let_go))

with tempfile.TemporaryDirectory(prefix="breenix-window-release-") as tmp:
    test = Path(tmp) / "window_release.rs"
    test.write_text(harness)
    binary = Path(tmp) / "window_release"
    subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT, check=True)
    behavior = subprocess.run([str(binary), "--test-threads=1", *sys.argv[1:]]).returncode

if missing:
    print("FAIL: these window operations let go of a buffer without waiting for its frames "
          "(no window_targets::release): " + ", ".join(missing))
sys.exit(1 if behavior or missing else 0)
