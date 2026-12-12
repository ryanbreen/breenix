// Drive kernel/src/gpu/progress.rs (synchronous enrollment and the QEMU progress
// readback) and kernel/src/gpu/retire.rs (hold and reading release) against
// stand-ins for the device, the virgl encoder and the rest of the core.
#![allow(dead_code)] // The core's other enrollment and retirement paths are outside these cases.
extern crate alloc;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "@ROOT@/kernel/src/gpu/rows.rs"]
mod rows;
use rows::Rows;
#[path = "@ROOT@/kernel/src/gpu/progress.rs"]
mod progress;
#[path = "@ROOT@/kernel/src/gpu/retire.rs"]
mod retire;

const EIO: i64 = -5;
const ENOMEM: i64 = -12;
static REAPER: AtomicU64 = AtomicU64::new(1);
static SENT: AtomicU64 = AtomicU64::new(0);
mod platform_config { pub fn is_qemu() -> bool { true } }
mod kind { pub const TARGET: u32 = 1; }
mod per_cpu {
    thread_local! { static TID: std::cell::Cell<u64> = const { std::cell::Cell::new(2) }; }
    pub struct Thread { pub id: u64 }
    pub fn current_thread() -> Option<Thread> { Some(Thread { id: TID.with(|t| t.get()) }) }
    pub fn set(id: u64) { TID.with(|t| t.set(id)); }
}
fn wake_reaper() {}
fn now_ns() -> u64 { 1 }
pub static GPU_RESOURCES: () = ();
pub static GPU_CONTEXTS: () = ();
fn gauge(_: &(), _: i32) {}
#[derive(Clone, Copy, PartialEq)]
enum CtxState { Live, Creating, Quarantined }
struct Arena { id: u32 }
enum Tag { Background, Sync(u64) }
struct Read { tag: Tag, ctx: u32, fence: u64, id: u32 }
enum Request { Virgl(Read), Retire(u32) }
impl Request {
    fn segment_count(&self) -> usize { 2 }
    fn is_upload(&self) -> bool { false }
    fn fence(&self) -> Option<u64> { match self { Request::Virgl(r) => Some(r.fence), Request::Retire(_) => None } }
    fn prepare(&mut self) -> Result<(), i64> { Ok(()) }
    fn admit(&mut self) {}
}
mod dev {
    use super::*;
    pub fn is_svga() -> bool { false }
    pub struct Retirement;
    impl Retirement {
        pub fn resource(self, _serial: u64, id: u32, _backing: ()) -> Request { Request::Retire(id) }
        pub fn context(self, _serial: u64, id: u32) -> Request { Request::Retire(id) }
    }
    pub fn ctx_destroy(_: Tag, id: u32) -> Option<Request> { Some(Request::Retire(id)) }
    pub fn resource_unref(_: Tag, id: u32, _: Option<()>) -> Option<Request> { Some(Request::Retire(id)) }
    #[cfg(target_arch = "x86_64")]
    pub fn backend() -> u32 { 0 }
}
#[cfg(target_arch = "x86_64")]
mod abi { pub mod backend { pub const GK208: u32 = 6; } }
mod virgl {
    use super::*;
    #[allow(clippy::too_many_arguments)]
    pub fn transfer_from_host(tag: Tag, ctx: u32, fence: u64, id: u32, _backing: (),
        x: u32, y: u32, w: u32, h: u32, offset: u64, pitch: u32) -> Option<Read> {
        assert_eq!((x, y, w, h, offset, pitch), (0, 0, 1, 1, 0, 256));
        Some(Read { tag, ctx, fence, id })
    }
}
struct Device { room: usize }
impl Device { fn has_room(&self, size: usize) -> bool { self.room >= size } }
struct Writer { ctx: u32, ended: bool }
impl Writer { fn ended(&self) -> bool { self.ended } }
struct Res {
    kind: u32, writers: u32, accepted: Vec<Writer>, reading: bool, cpu_reading: bool, progress_context: Option<u32>,
    invalid: bool, lost: bool, backing: (), pitch: u32, epoch: u64, holds: u32, dropped: bool,
    unref: Option<(u64, dev::Retirement)>,
}
struct Presenting { id: u32 }
struct Sub { present: Option<Presenting>, published: bool, requests: u32, sent_ns: Option<u64>, written: Vec<u32>, ctx: u32 }
struct Ctx {
    scratch: u32, busy: bool, inflight: VecDeque<u64>, state: CtxState, device_alive: bool, dropped: bool,
    destroy: Option<(u64, dev::Retirement)>, vertex_arena: Option<Arena>, private_scratch: Vec<Arena>,
    vb: u32, scratch_texture: u32,
}
struct SyncReq {
    upload: Option<(u32, u64)>, created: Option<u32>, ctx: u32, sent_ns: Option<u64>, holds: Vec<u32>, reading: Vec<u32>,
    failed: bool, why: u32, warm: Option<u64>,
}
struct Done;
struct Core {
    reset_wanted: bool, resetting: bool, stalled: bool, backlog: VecDeque<(u64, Request)>,
    subs: Rows<u64, Sub>, resources: Rows<u32, Res>, dev: Option<Device>,
    syncs: Rows<u64, SyncReq>, done: Rows<u64, Option<Done>>, canvas: Vec<(u32, ())>,
    contexts: Rows<u32, Ctx>, retirement_slots: usize,
    epoch: u64, next: u64, next_fence: u64, flushes: u32, pump_model: bool,
}
impl Core {
    fn serial(&mut self) -> u64 { self.next += 1; self.next }
    fn device_fence(&mut self) -> u64 { self.next_fence += 1; self.next_fence }
    fn can_queue(&self, req: &Request) -> bool { self.dev.as_ref().is_some_and(|d| d.has_room(req.segment_count())) }
    fn reserve_backlog(&mut self, count: usize) -> Result<(), i64> {
        self.backlog.try_reserve(self.retirement_slots + count).map_err(|_| ENOMEM)
    }
    fn queue_retirement(&mut self, _epoch: u64, serial: u64, _req: Request) -> Option<u64> { Some(serial) }
    fn background(&mut self, _req: Request) {}
    fn background_in(&mut self, _epoch: u64, _req: Request) -> Option<u64> { None }
    fn reap_all(&mut self) {}
    fn watchdog(&mut self, _now: u64) {}
    fn flush(&mut self) {
        self.flushes += 1;
        if !self.pump_model { return; }
        // The render was not sent when its waiter last inspected progress.
        self.subs.get_mut(&1).unwrap().sent_ns = Some(1);
        while let Some((_, Request::Virgl(read))) = self.backlog.pop_front() {
            assert_eq!((read.ctx, read.id), (3, 7));
            // The model host makes the render fence visible only after this
            // draining transfer, without another waiter or interrupt.
            self.subs.get_mut(&1).unwrap().published = true;
        }
    }
    fn new() -> Self {
        let mut c = Self { reset_wanted: false, resetting: false, stalled: false, backlog: VecDeque::new(),
            subs: Rows::new(), resources: Rows::new(), dev: Some(Device { room: 2 }), syncs: Rows::new(),
            done: Rows::new(), canvas: vec![], contexts: Rows::new(), retirement_slots: 0,
            epoch: 1, next: 0, next_fence: 0, flushes: 0, pump_model: false };
        c.subs.try_insert(1, Sub { present: None, published: false, requests: 1, sent_ns: Some(0), written: vec![7], ctx: 3 }).unwrap();
        c.resources.try_insert(7, target(1, vec![Writer { ctx: 3, ended: false }])).unwrap();
        c.contexts.try_insert(3, Ctx { scratch: 7, busy: false, inflight: VecDeque::new(), state: CtxState::Live,
            device_alive: true, dropped: false, destroy: None, vertex_arena: None, private_scratch: vec![],
            vb: 0, scratch_texture: 0 }).unwrap();
        c
    }
}
fn target(writers: u32, accepted: Vec<Writer>) -> Res {
    Res { kind: kind::TARGET, writers, accepted, reading: false, cpu_reading: false, progress_context: None,
        invalid: false, lost: false, backing: (), pitch: 256, epoch: 1, holds: 1, dropped: false, unref: None }
}
fn queued_read(c: &Core) -> &Read {
    let Request::Virgl(read) = &c.backlog[0].1 else { panic!("the drain is not a transfer") };
    read
}
fn res(c: &Core, id: u32) -> &Res { c.resources.get(&id).unwrap() }
fn res_mut(c: &mut Core, id: u32) -> &mut Res { c.resources.get_mut(&id).unwrap() }

#[test]
fn drain_stays_queued_and_pinned_until_its_own_completion() {
    let mut c = Core::new();
    let sent = SENT.load(Ordering::Acquire);
    c.progress_readback();
    assert_eq!(c.flushes, 0, "the waiter must leave device notification to kgpu");
    assert_ne!(SENT.load(Ordering::Acquire), sent, "a kgpu that has not blocked yet must see the queued transfer");
    assert_eq!(c.backlog.len(), 1);
    let read = queued_read(&c);
    let Tag::Sync(serial) = read.tag else { panic!("the drain is not synchronous") };
    assert_eq!((read.ctx, read.id), (3, 7));
    assert!(read.fence > 0);
    let s = c.syncs.get(&serial).unwrap();
    assert_eq!(s.ctx, 3);
    assert!(s.created.is_none(), "a progress drain is not a resource allocation");
    assert!(s.sent_ns.is_none() && s.upload.is_none() && s.warm.is_none());
    assert!(!c.done.contains_key(&serial), "the drain's waiter left at once");
    assert!(!s.failed && s.why == 0);
    assert_eq!((&s.holds, &s.reading), (&vec![7], &vec![7]));
    assert_eq!(res(&c, 7).holds, 2);
    c.end_reading(7);
    assert!(res(&c, 7).reading);
    assert_eq!(res(&c, 7).progress_context, Some(3));
    c.progress_readback();
    assert_eq!(c.backlog.len(), 1, "only one drain may hold a target");
    c.syncs.remove(&serial);
    c.unhold(7);
    c.end_reading(7);
    assert!(!res(&c, 7).reading);
    assert_eq!(res(&c, 7).progress_context, None);
    assert_eq!(res(&c, 7).holds, 1, "the original submission still owns its hold");
}

#[test]
fn no_drain_behind_backpressure_or_foreign_writers() {
    for variant in 0..5 {
        let mut c = Core::new();
        match variant {
            0 => c.dev.as_mut().unwrap().room = 0,
            1 => res_mut(&mut c, 7).reading = true,
            2 => res_mut(&mut c, 7).lost = true,
            3 => { let r = res_mut(&mut c, 7); r.writers = 2; r.accepted.push(Writer { ctx: 4, ended: false }); },
            _ => c.subs.get_mut(&1).unwrap().requests = 0,
        }
        c.progress_readback();
        assert!(c.backlog.is_empty() && c.syncs.is_empty());
        assert_eq!(res(&c, 7).holds, 1);
    }
}

#[test]
fn worker_cannot_queue_progress_for_itself() {
    per_cpu::set(REAPER.load(Ordering::Acquire));
    assert_eq!(per_cpu::current_thread().unwrap().id, 1);
    let mut c = Core::new();
    c.progress_readback();
    assert!(c.backlog.is_empty(), "kgpu cannot wait for work only kgpu can send");
}

#[test]
fn worker_drains_a_render_sent_after_the_waiter_checked() {
    per_cpu::set(REAPER.load(Ordering::Acquire));
    let mut c = Core::new();
    c.pump_model = true;
    c.subs.get_mut(&1).unwrap().sent_ns = None;
    c.pump();
    assert!(c.subs.get(&1).unwrap().published, "render sent by kgpu still needs the sleeping waiter's 250 ms fallback to queue its drain");
    assert!(c.backlog.is_empty(), "kgpu must send its own drain before blocking");
    assert_eq!(c.flushes, 2);
}

#[test]
fn worker_drains_a_standalone_present_without_another_render() {
    per_cpu::set(REAPER.load(Ordering::Acquire));
    let mut c = Core::new();
    c.pump_model = true;
    let sub = c.subs.get_mut(&1).unwrap();
    sub.written.clear();
    sub.present = Some(Presenting { id: 7 });
    let resource = res_mut(&mut c, 7);
    resource.writers = 0;
    resource.accepted.clear();
    c.pump();
    assert!(c.subs.get(&1).unwrap().published, "standalone present still requires unrelated GPU traffic to drain its fence");
    assert!(c.backlog.is_empty());
}

#[test]
fn ordinary_sync_callers_still_dispatch_their_requests() {
    let mut c = Core::new();
    let r = Request::Virgl(Read { tag: Tag::Sync(20), ctx: 3, fence: 9, id: 7 });
    assert!(c.start_sync(20, r, 3, &[7], &[], None).is_ok());
    assert_eq!(c.flushes, 1);
    assert!(c.done.contains_key(&20), "a waited request keeps its answer slot");
}

#[test]
fn progress_dma_allows_later_gpu_writers_but_cpu_reads_exclude_them() {
    let mut c = Core::new();
    c.progress_readback();
    assert!(!progress::cpu_read_excludes(&c.resources, &[7]),
        "a queued progress transfer cannot block a later GPU writer");
    res_mut(&mut c, 7).progress_context = None;
    assert!(progress::cpu_read_excludes(&c.resources, &[7]), "an ordinary CPU read still excludes GPU writers");
}

#[test]
fn drain_reads_the_drawn_target_and_other_contexts_pass_it() {
    let mut c = Core::new();
    c.contexts.get_mut(&3).unwrap().scratch = 9;
    c.resources.try_insert(9, target(0, vec![])).unwrap();
    c.progress_readback();
    let read = queued_read(&c);
    assert_eq!((read.ctx, read.id), (3, 7), "the drain must download the target the pending submission draws");
    assert_ne!(read.id, c.contexts.get(&3).unwrap().scratch, "a private scratch target is not behind the pending writes");
    assert_eq!((res(&c, 7).holds, res(&c, 9).holds), (2, 1));
    assert!(res(&c, 7).reading && !res(&c, 9).reading);
    assert_eq!(res(&c, 7).progress_context, Some(3));
    assert!(!progress::cpu_read_excludes(&c.resources, &[7]),
        "another context's submission passes a progress transfer it does not own");
}
