// Drive kernel/src/gpu/retire.rs, the core's resource and context retirement,
// against stand-ins for the device requests and the rest of the core.
#![allow(dead_code)] // The core's other retirement paths are outside these cases.
extern crate alloc;
use std::{collections::VecDeque, sync::Arc};

#[path = "@ROOT@/kernel/src/gpu/rows.rs"]
mod rows;
use rows::Rows;
#[path = "@ROOT@/kernel/src/gpu/retire.rs"]
mod retire;

pub struct Pages;
#[derive(Clone, Copy, PartialEq)]
pub enum CtxState { Live, Creating, Quarantined }
pub struct Arena { pub id: u32 }
pub enum Tag { Background, Sync(u64) }
#[derive(Debug, PartialEq)]
pub enum Request { ResourceUnref(u32), ContextDestroy(u32) }
pub mod dev {
    use super::*;
    /// A reserved retirement command and its receipt.
    pub struct Retirement;
    impl Retirement {
        pub fn resource(self, _serial: u64, id: u32, _pages: Arc<Pages>) -> Request { Request::ResourceUnref(id) }
        pub fn context(self, _serial: u64, id: u32) -> Request { Request::ContextDestroy(id) }
    }
    pub fn ctx_destroy(_: Tag, id: u32) -> Option<Request> { Some(Request::ContextDestroy(id)) }
    pub fn resource_unref(_: Tag, id: u32, _: Option<Arc<Pages>>) -> Option<Request> { Some(Request::ResourceUnref(id)) }
    #[cfg(target_arch = "x86_64")]
    pub fn backend() -> u32 { 0 }
}
#[cfg(target_arch = "x86_64")]
pub mod abi { pub mod backend { pub const GK208: u32 = 6; } }
pub struct Res {
    pub dropped: bool, pub holds: u32, pub writers: u32, pub reading: bool, pub cpu_reading: bool,
    pub progress_context: Option<u32>, pub unref: Option<(u64, dev::Retirement)>, pub lost: bool,
    pub backing: Arc<Pages>, pub epoch: u64,
}
pub struct Ctx {
    pub busy: bool, pub inflight: VecDeque<u64>, pub state: CtxState, pub device_alive: bool, pub dropped: bool,
    pub destroy: Option<(u64, dev::Retirement)>, pub vertex_arena: Option<Arena>, pub private_scratch: Vec<Arena>,
    pub vb: u32, pub scratch: u32, pub scratch_texture: u32,
}
pub struct SyncReq { pub ctx: u32, pub reading: Vec<u32> }
pub static GPU_RESOURCES: () = ();
pub static GPU_CONTEXTS: () = ();
pub fn gauge(_: &(), _: i32) {}
pub struct Core {
    pub resources: Rows<u32, Res>, pub contexts: Rows<u32, Ctx>, pub syncs: Rows<u64, SyncReq>,
    pub retirement_slots: usize, pub epoch: u64, pub canvas: Vec<(u32, ())>, pub queued: Vec<Request>,
}
impl Core {
    fn queue_retirement(&mut self, _epoch: u64, serial: u64, req: Request) -> Option<u64> {
        self.retirement_slots -= 1;
        self.syncs.remove(&serial);
        self.queued.push(req);
        Some(serial)
    }
    fn background(&mut self, req: Request) { self.queued.push(req); }
    fn background_in(&mut self, _epoch: u64, req: Request) -> Option<u64> { self.queued.push(req); Some(0) }
}

fn core() -> Core {
    Core {
        resources: Rows::new(), contexts: Rows::new(), syncs: Rows::new(), retirement_slots: 0,
        epoch: 1, canvas: Vec::new(), queued: Vec::new(),
    }
}
fn insert<K: Ord, V>(rows: &mut Rows<K, V>, key: K, value: V) {
    rows.try_reserve(1).unwrap();
    rows.insert_reserved(key, value);
}
fn context(dropped: bool) -> Ctx {
    Ctx {
        busy: false, inflight: VecDeque::new(), state: CtxState::Live, device_alive: true, dropped,
        destroy: None, vertex_arena: None, private_scratch: Vec::new(), vb: 0, scratch: 0, scratch_texture: 0,
    }
}

#[test]
fn a_dying_compositor_keeps_its_device_context_until_its_sync_drain_returns() {
    let mut c = core();
    insert(&mut c.contexts, 7, context(true));
    insert(&mut c.syncs, 81, SyncReq { ctx: 7, reading: Vec::new() });
    c.settle(7);
    assert!(c.queued.is_empty(), "device context destroyed while its synchronous drain still owns it");
    assert!(c.contexts.get(&7).unwrap().device_alive);
    c.syncs.remove(&81);
    c.settle(7);
    assert_eq!(c.queued, vec![Request::ContextDestroy(7)]);
    assert!(!c.contexts.contains_key(&7));
    // A settled context is forgotten: settling it again queues no second destroy.
    c.settle(7);
    assert_eq!(c.queued.len(), 1);
}

#[test]
fn a_reserved_destroy_retires_through_its_slot() {
    let mut c = core();
    let mut ctx = context(true);
    ctx.destroy = Some((90, dev::Retirement));
    insert(&mut c.contexts, 7, ctx);
    insert(&mut c.syncs, 90, SyncReq { ctx: 0, reading: Vec::new() });
    c.retirement_slots = 1;
    c.settle(7);
    assert_eq!(c.queued, vec![Request::ContextDestroy(7)]);
    assert_eq!(c.retirement_slots, 0);
    assert!(!c.contexts.contains_key(&7));
}

#[test]
fn kill_after_first_resource_ack_does_not_reset_surviving_fronts() {
    let mut c = core();
    let (vb, scratch, scratch_texture) = (11, 12, 13);
    for (serial, id) in [(21, vb), (22, scratch), (23, scratch_texture)] {
        insert(&mut c.resources, id, Res {
            dropped: false, holds: 0, writers: 0, reading: false, cpu_reading: false, progress_context: None,
            unref: Some((serial, dev::Retirement)), lost: false, backing: Arc::new(Pages), epoch: 1,
        });
        insert(&mut c.syncs, serial, SyncReq { ctx: 0, reading: Vec::new() });
        c.retirement_slots += 1;
    }
    c.await_creation([vb, scratch, scratch_texture]);
    // Only the first resource creation returned before SIGKILL interrupted setup.
    c.resources.get_mut(&vb).unwrap().lost = false;
    for id in [vb, scratch, scratch_texture] {
        c.resources.get_mut(&id).unwrap().dropped = true;
        c.free_if_unused(id);
    }
    assert_eq!(c.queued, vec![Request::ResourceUnref(vb)],
        "cleanup unreferences device resources whose creation never ran");
    assert!(c.resources.is_empty());
    assert!(c.syncs.is_empty(), "an unsent unref kept its receipt");
    assert_eq!(c.retirement_slots, 0, "an unsent unref kept its retirement slot");
}
