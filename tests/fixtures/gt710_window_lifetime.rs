#![allow(dead_code)] // Production records include fields exercised by the other native harnesses.
#![feature(allocator_api)]
extern crate alloc;
use std::{cell::{Cell,RefCell},collections::BTreeMap,sync::{Arc,Mutex,MutexGuard,atomic::{AtomicBool,AtomicU32,AtomicU64,Ordering}}};
#[path="ROOT/kernel/src/gpu/rows.rs"] mod rows;
use rows::Rows;
const PAGE:usize=4096;
const EINVAL:i64=22;
const ENODEV:i64=19;
const ENOMEM:i64=12; const EIO:i64=5; const EAGAIN:i64=11; const RESOURCE_QUOTA:usize=4096;
const EINTR:i64=4;
const MEMORY_QUOTA:u64=128<<20;
thread_local! {
    static BACKEND:Cell<u32>=const {Cell::new(6)};
    static OWNER:RefCell<(gk208::resource::Resources<gpu::dma::Pages>,gk208::memory::allocator::Allocator,Model)>=
        RefCell::new((gk208::resource::Resources::new(),gk208::memory::allocator::Allocator::new(1<<30,&[]).unwrap(),Model::default()));
    static CORE:RefCell<Core>=RefCell::default();
    static PROCESS:RefCell<process::ProcessManager>=RefCell::new(process::ProcessManager::new());
    static RECEIPTS:RefCell<Vec<(u64,gk208::adapter::Request)>>=RefCell::default();
    static CLOCK:Cell<u64>=const {Cell::new(0)};
    static COMPLETE_AT:Cell<u64>=const {Cell::new(25)};
    static CONTEXT_DROPS:Cell<usize>=const {Cell::new(0)};
    static RESOURCE_DROPS:Cell<usize>=const {Cell::new(0)};
    static UNREFS:RefCell<Vec<u32>>=RefCell::new(Vec::new());
    static NEXT:Cell<u32>=const {Cell::new(1)};
}
#[derive(Default)] struct Totals{device_errors:u64}
#[derive(Default)]
struct Proc {
    totals: Totals,
    quota: gpu::quota::Quota,
    resources: Rows<u64, u32>,
    contexts: Rows<u64, u32>,
    prepared_context: Option<u64>,
    creating: bool,
    framebuffer: Option<()>,
    presents: u64,
}
#[derive(PartialEq)] enum CtxState {Live,Creating,Quarantined}
struct Scratch{id:u32}
struct Ctx {totals:Totals,errors_in_row:u32,owner:u64,state:CtxState,dropped:bool,device_alive:bool,busy:bool,inflight:Vec<u64>,vertex_arena:Option<Scratch>,private_scratch:Vec<Scratch>,vb:u32,scratch:u32,scratch_texture:u32,destroy:Option<(u64,dev::Retirement)>}
struct Resource {owner:u64,backing:Arc<Pages>,holds:u32,writers:u32,reading:bool,cpu_reading:bool,invalid:bool,invalidated_by:u64,window_owner_hold:bool,dropped:bool,lost:bool,epoch:u64,unref:Option<(u64,dev::Retirement)>}
#[derive(Default)] struct SyncReq{ctx:u32,warm:Option<u64>,upload:Option<(u32,u64)>,holds:Vec<u32>,reading:Vec<u32>,created:Option<u32>}
struct Done{answer:u32}
impl Done{fn matches_fence(&self,_:u64)->bool{true}fn none(_:Tag)->Self{panic!("fixture models answered requests");}}
mod completion{pub fn finish_write(_: &mut bool,_: &mut u64,_:u64,_:bool,_:bool){panic!("fixture does not submit uploads");}}
#[derive(Default)]
struct Core {
    syncs: BTreeMap<u64, SyncReq>,
    done: BTreeMap<u64, Option<Done>>,
    canvas: Vec<(u32, ())>,
    procs: Rows<u64, Proc>,
    resources: BTreeMap<u32, Resource>,
    contexts: BTreeMap<u32, Ctx>,
    epoch: u64,
    retirement_slots: usize,
    wedged: Option<()>,
    serial: u64,
}
impl Core {
    fn fault(&mut self){panic!("unexpected device fault");}
    fn warm_returned(&mut self,_:Option<bool>){panic!("fixture does not warm contexts");}
    fn handle(&mut self)->u64{NEXT.with(|n|{let id=n.get();n.set(id+1);u64::from(id)+20000})}
    // CREATE_PROC
    // RESERVE_HANDLE
    fn ctx_of(&self,owner:u64,h:u64)->Option<u32>{self.procs.get(&owner)?.contexts.get(&h).copied()}
    // SETTLE
    fn background(&mut self,r:gk208::adapter::Request){self.background_in(0,r);}
    fn background_in(&mut self,_:u64,r:gk208::adapter::Request)->Option<u64>{
        self.serial+=1;
        self.syncs.insert(self.serial,SyncReq::default());
        RECEIPTS.with(|q|q.borrow_mut().push((self.serial,r)));
        Some(self.serial)
    }
    fn queue_retirement(&mut self,_:u64,_:u64,_:gk208::adapter::Request)->Option<u64>{
        unreachable!("GK208 has no reserved VirGL or SVGA retirement")
    }
    // CORE_LIFETIME
}
fn with_core<T>(f:impl FnOnce(&mut Core)->T)->Option<T>{Some(CORE.with(|c|f(&mut c.borrow_mut())))}
fn notify(){}
fn wait_for<T>(
    deadline: Option<u64>,
    interruptible: bool,
    mut ready: impl FnMut(&mut Core) -> Option<T>,
) -> Result<T, ()> {
    assert_eq!(deadline, None);
    assert!(!interruptible);
    for _ in 0..=1000 {
        if let Some(value) = with_core(&mut ready).flatten() {
            return Ok(value);
        }
        time::sleep_ms(1).unwrap();
    }
    panic!("modeled native retirement never completed");
}
mod syscall {pub fn fatal_signal_pending()->bool{false}}
mod display {pub fn ended(_: &mut super::Core,_:u64){}}
static GPU_RESOURCES:u8=0; static GPU_CONTEXTS:u8=1;
fn gauge(kind: &u8,n:i64){assert_eq!(n,-1);if *kind==0{RESOURCE_DROPS.with(|c|c.set(c.get()+1));}else{CONTEXT_DROPS.with(|c|c.set(c.get()+1));}}
// READ_RELEASES
fn begin_capture(id:u32){with_core(|c|{let r=c.resources.get_mut(&id).unwrap();
    // CAPTURE_MARK
});}
fn finish_capture(id:u32){
    // CAPTURE_TAIL
}
// DESTROY_RESOURCE
// DESTROY_CONTEXT
fn create_context_with_catalogue(owner:u64,warm:bool)->Result<(u64,u32),i64>{
    assert!(!warm);
    let id=NEXT.with(|n|{let id=n.get();n.set(id+1);id});let h=u64::from(id)+10000;
    drop(gk208::resource::ctx_create(Tag::Background,id).unwrap());
    with_core(|c|{c.contexts.insert(id,Ctx{totals:Totals::default(),errors_in_row:0,owner,state:CtxState::Live,dropped:false,device_alive:true,busy:false,inflight:vec![],vertex_arena:None,private_scratch:vec![],vb:0,scratch:0,scratch_texture:0,destroy:None});c.create_proc(owner).unwrap().contexts.try_insert(h,id).unwrap();});
    Ok((h,0))
}
struct CreationGuard;
impl CreationGuard {fn acquire(_:u64)->Result<Self,i64>{Ok(Self)}}
fn attach_all(_: &[(u32,u32)])->Result<Vec<Result<(),i64>>,i64>{Ok(vec![Ok(())])}
mod tracing {pub mod providers {pub mod gpu {
    pub static GPU_RESOURCE_BYTES:()=(); pub fn gauge(_: &(),_:i64){}
}}}
mod memory {
    pub mod vma {pub struct Vma{pub bytes:std::cell::Cell<u64>}impl Vma{pub fn size(&self)->u64{self.bytes.get()}}}
    pub mod vma_index {
        pub struct VmaIndex(pub Vec<super::vma::Vma>);
        impl VmaIndex {
            pub fn bytes(&self) -> u64 {
                self.0.iter().map(|vma| vma.size()).sum()
            }
        }
    }
    pub mod address_space {
        use crate::{process::limits::Limits, Arc, Cell, Lock, MutexGuard};
        use super::{vma::Vma, vma_index::VmaIndex};

        pub struct Mapping {
            pub image_size: u64,
            pub heap_start: u64,
            pub heap_end: u64,
            pub vmas: VmaIndex,
            pub group: u64,
            pub limits: Arc<Limits>,
        }
        impl Mapping {
            /// Every caller here is of the process that the space was made for.
            pub fn caller_limits(&self) -> &Limits {
                &self.limits
            }
            // HEAP_BYTES
        }
        #[derive(Default)]
        pub struct Tables {
            pub stack_top: u64,
            pub stack_bottom: u64,
        }
        impl Tables {
            // STACK_BYTES
        }
        pub struct AddressSpace {
            mapping: Lock<Mapping>,
            tables: Lock<Tables>,
        }
        impl AddressSpace {
            pub fn new(group: u64) -> Self {
                Self {
                    mapping: Lock::new(Mapping {
                        image_size: 0,
                        heap_start: 0,
                        heap_end: 0,
                        vmas: VmaIndex(vec![Vma { bytes: Cell::new(0) }]),
                        group,
                        limits: Arc::default(),
                    }),
                    tables: Lock::new(Tables::default()),
                }
            }
            pub fn read(&self)->MutexGuard<'_,Mapping>{self.mapping.lock()}
            pub fn write(&self)->MutexGuard<'_,Mapping>{self.mapping.lock()}
            pub fn tables(&self)->MutexGuard<'_,Tables>{self.tables.lock()}
        }
        pub fn space_of(tgid:u64)->Option<Arc<AddressSpace>>{
            crate::PROCESS.with(|p|p.borrow().rows.get(&tgid).map(|row|row.space.clone()))
        }
        // SPACE_RESERVE
    }
}
mod process {
    use super::*;
    #[derive(Clone,Copy,PartialEq)] pub struct ProcessId(u64);
    impl ProcessId{pub fn new(id:u64)->Self{Self(id)}pub fn as_u64(self)->u64{self.0}}
    pub mod limits {
        use super::*;
        use crate::memory::address_space::{Mapping,Tables};
        pub const AS:usize=0;
        #[derive(Default)] pub struct Limits{pub gpu_bytes:AtomicU64}
        pub struct Limit{pub soft:u64}
        impl Limits {
            // LIMITS_RELEASE
            pub fn get(&self, resource: usize) -> Limit {
                assert_eq!(resource, AS);
                Limit { soft: u64::MAX }
            }
        }
        // MAPPED_BYTES
        // LIMITS_RESERVE
    }
    use crate::memory::address_space::AddressSpace;
    pub struct Process{pub space:Arc<AddressSpace>,pub thread_group_id:Option<u64>,pub exit_started:bool,pub group_end_status:Option<i32>,pub terminated:bool}
    impl Process {
        pub fn is_terminated(&self)->bool{self.terminated}
    }
    pub struct ProcessManager{pub rows:BTreeMap<u64,Process>}
    impl ProcessManager {
        pub fn new()->Self{
            let owner=Arc::new(AddressSpace::new(7));
            let holder=Arc::new(AddressSpace::new(8));
            let rows=[(7,7,owner.clone()),(8,8,holder),(9,7,owner)].into_iter().map(|(id,group,space)|
                (id,Process{space,thread_group_id:Some(group),exit_started:false,group_end_status:None,terminated:false})).collect();
            Self{rows}
        }
        pub fn get_process(&self,id:ProcessId)->Option<&Process>{self.rows.get(&id.0)}
        pub fn find_process_by_thread(&self,tid:u64)->Option<(ProcessId,&Process)>{self.rows.get(&tid).map(|p|(ProcessId(tid),p))}
        pub fn thread_group_peer_ids(&self,pid:ProcessId)->impl Iterator<Item=ProcessId>+'_{
            let group=self.rows[&pid.0].thread_group_id;
            self.rows.iter().filter(move |(id,p)|**id!=pid.0 && p.thread_group_id==group).map(|(id,_)|ProcessId(*id))
        }
    }
    pub fn with_process_manager<T>(f:impl FnOnce(&ProcessManager)->T)->Option<T>{Some(PROCESS.with(|p|f(&p.borrow())))}
}
mod abi {pub mod backend {pub const GK208:u32=6;}}
mod kind {pub const BUFFER:u32=3;pub const TARGET:u32=1;}
mod format {pub const B8G8R8A8:u32=0;pub fn bytes(f:u32)->u32{if f==2{1}else{4}}}
#[path="ROOT/kernel/src/gpu/quota.rs"] pub(crate) mod quota;
mod gpu {
    pub(crate) use crate::quota;
    pub(crate) use crate::targets as window_targets;
    #[path="ROOT/kernel/src/gpu/text.rs"] pub mod text;
    pub mod dev {
        pub enum Tag {Background,Sync(u64)}
        // Only the virtual backends preallocate retirement commands.
        pub enum Retirement {}
        impl Retirement {
            pub fn resource(self,_:u64,_:u32,_:std::sync::Arc<super::dma::Pages>)->crate::gk208::adapter::Request{match self{}}
            pub fn context(self,_:u64,_:u32)->crate::gk208::adapter::Request{match self{}}
        }
        pub(crate) use crate::gk208::resource::ctx_destroy;
        pub fn ok(answer:u32)->bool{answer==0x60000000}
        pub fn resource_unref(tag:Tag,id:u32,backing:Option<std::sync::Arc<super::dma::Pages>>)->Option<crate::gk208::adapter::Request>{
            crate::UNREFS.with(|seen|seen.borrow_mut().push(id));
            crate::gk208::resource::resource_unref(tag,id,backing)
        }
        pub fn backend()->u32{crate::BACKEND.with(|b|b.get())}
        pub fn is_svga()->bool{backend()==5}
    }
    pub mod dma {
        pub struct Pages{count:usize,_copy_charge:Option<super::quota::Charge>}
        impl Pages {
            pub fn new(count:usize)->Option<Self>{Some(Self{count,_copy_charge:None})}
            pub fn count(&self)->usize{self.count}
            pub fn bytes(&self)->usize{self.count*crate::PAGE}
            pub fn page_addr(&self,i:usize)->u64{0x200000+i as u64*4096}
            pub fn identify(&self,_:&str,_:u32,_:u32){}
            // CHARGE_COPY
        }
    }
}
use gpu::{dev,dev::Tag,dma::Pages,quota::Charge};
mod console {
    use super::*;
    // PITCH
    pub(super) fn resource_with(ctx:u32,k:u32,f:u32,w:u32,h:u32,scanout:bool,pages:Arc<Pages>)->Result<u32,i64>{
        assert!(with_core(|c|c.contexts.contains_key(&ctx)).unwrap());
        let id=NEXT.with(|n|{let id=n.get();n.set(id+1);id});
        gk208::resource::resource_create(dev::Tag::Background,id,k,f,w,h,scanout).ok_or(ENOMEM)?;
        drop(gk208::resource::attach_backing(dev::Tag::Background,id,pages.clone()).ok_or(ENOMEM)?);
        with_core(|c|{c.resources.insert(id,Resource{owner:0,backing:pages,holds:1,writers:0,reading:false,cpu_reading:false,invalid:false,invalidated_by:0,window_owner_hold:false,dropped:false,lost:false,epoch:c.epoch,unref:None});});
        Ok(id)
    }
    pub(super) fn target_pitch(w:u32)->u32{pitch_of(kind::TARGET,format::B8G8R8A8,w)}
}
// BACKING_LEN
// DEVICE_FRAMES
mod irq_safe_mutex {pub use crate::Lock as IrqSafeMutex;}
pub struct Lock<T>(Mutex<T>);
impl<T> Lock<T>{const fn new(t:T)->Self{Self(Mutex::new(t))}fn lock(&self)->MutexGuard<'_,T>{self.0.lock().unwrap()}}
mod targets {
    use super::*;
    // CONTEXT
    // RETIRE_CONSTANTS
    // RETIRE
    // TARGET_RELEASE
    // TARGET_RECORD
    impl Target {
        // TARGET_MAKE
        // TARGET_END
        // TARGET_LET_GO
        // TARGET_REVOKE
        pub fn len(&self)->u64{self.bytes}
        pub fn clear(&self)->Result<(),i64>{Ok(())}
        pub fn new(owner:u64,w:u32,h:u32)->Arc<Self>{Self::make(owner,w,h).unwrap()}
        pub fn resource(&self)->u32{self.id}
    }
    // TARGET_DROP
}
use targets::Target;
#[derive(Default)]
struct Model{words:BTreeMap<u64,u64>,fail:bool}
impl gk208::vm::Io for Model {
    fn read(&mut self,a:u64)->Result<u64,&'static str>{Ok(*self.words.get(&a).unwrap_or(&0))}
    fn write(&mut self,a:u64,v:u64)->Result<(),&'static str>{self.words.insert(a,v);Ok(())}
    fn flush(&mut self)->Result<(),&'static str>{Ok(())}
    fn invalidate(&mut self,_:u64)->Result<u32,&'static str>{if self.fail{Err("withheld invalidation")}else{Ok(0)}}
    fn register(&mut self,_:usize)->u32{0}
}
mod gk208 {
    #[allow(dead_code)] // Full hardware memory modules at the modeled MMIO boundary.
    #[path="ROOT/kernel/src/gpu/gk208/memory.rs"] pub mod memory;
    #[allow(dead_code)]
    #[path="ROOT/kernel/src/gpu/gk208/vm.rs"] pub mod vm;
    #[allow(dead_code)]
    #[path="ROOT/kernel/src/gpu/gk208/copy.rs"] pub mod copy;
    // RESOURCE_MODULE
    pub use resource::present;
    pub mod adapter {
        use alloc::sync::Arc;
        use crate::dev::Tag;
        pub struct Operation;
        pub struct EncodedDraw;
        #[allow(dead_code)] // Complete request record; only storage retirement runs here.
        // STORAGE_REQUEST
        impl Request {
            // STORAGE_CONSTRUCTOR
        }
    }
    pub mod ce {
        pub fn with_resources<T>(f:impl FnOnce(&mut super::resource::Resources<crate::Pages>,&mut super::memory::allocator::Allocator,&mut crate::Model)->Result<T,&'static str>)->Result<T,&'static str>{
            crate::OWNER.with(|s|{let mut s=s.borrow_mut();let(r,a,io)=&mut *s;f(r,a,io)})
        }
    }
}
mod window {
    use super::*;
    use mem::Mem;
    use breengel_abi::{errno::{EPERM,ENOENT},limits};
    pub struct Caller{pub tgid:u64}
    impl Caller{pub fn current()->Result<Self,i32>{Ok(Self{tgid:7})}pub fn is_root(&self)->bool{true}}
    #[derive(Default)] pub struct Waits{pub acquire:Queue,pub events:Queue}
    #[derive(Default)] pub struct Queue;
    impl Queue{fn notify_all(&self){}}
    pub struct Buffer{pub mem:Arc<Target>}
    pub struct Tree{pub bytes:Vec<u8>}
    impl Tree{fn len(&self)->u64{self.bytes.len() as u64}}
    pub struct Window{pub tree_addr:u64,pub id:u64,pub owner:u64,pub holder:Option<u64>,pub front:Option<usize>,pub buffers:Vec<Buffer>,pub tree:Arc<Tree>,pub width:u32,pub height:u32,pub front_commit:u64,pub waits:Arc<Waits>,pub present:Present,pub registered:bool}
    impl Window{fn tree_len(&self)->u64{64*1024}}
    pub struct Present{pub shown:()}
    pub struct State;
    impl State{fn uncover(&mut self,_:()){}}
    #[derive(Clone,Copy)] pub struct Claim{pub holder:u64,pub grant:u64}
    // REMNANT
    pub struct Registry{pub windows:BTreeMap<u64,Window>,pub remnants:Rows<u64,Remnant>,pub claim:Option<Claim>,pub present:State,pub snapshot:Option<Reserved>}
    pub struct Reserved{pub owner:u64}
    impl Registry{
    fn geometry_changed(&mut self){}
    // INVOLVES
    fn window(&mut self,id:u64,c:&Caller,allow:fn(bool,bool,&Caller)->bool)->Result<&mut Window,i32>{
        let w=self.windows.get_mut(&id).ok_or(ENOENT)?;
        if !allow(w.owner==c.tgid,false,c){return Err(EPERM);}Ok(w)
    }}
    mod who{use super::Caller;pub fn owner(o:bool,_:bool,_:&Caller)->bool{o}}
    pub mod mem{
        pub use super::Tree as Mem;
        pub fn revoke_claim(_:u64){panic!("no process here holds the compositor claim")}
        pub fn unmap(tree:&Mem,_:u64){
            let space=crate::space_of(7).unwrap();
            let mapping=space.write();
            let bytes=&mapping.vmas.0[0].bytes;
            bytes.set(bytes.get()-tree.len());
        }
        pub fn unmapped_len(_: &Mem,_:u64,_:&crate::memory::vma_index::VmaIndex)->u64{0}
    }
    // CHARGED_BYTES
    pub static REGISTRY:Lock<Registry>=Lock::new(Registry{windows:BTreeMap::new(),remnants:Rows::new(),claim:None,present:State,snapshot:None});
    mod pipeline {pub fn record(_:u32,_:u64,_:u64,_:u64){}}
    pub mod scene{
        use super::*;
        pub static CHANGES:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
        pub fn invalidate(tgid:u64){let mut reg=REGISTRY.lock();if reg.snapshot.as_ref().is_some_and(|s|s.owner==tgid){reg.snapshot=None;}}
        pub fn changed(){CHANGES.fetch_add(1,std::sync::atomic::Ordering::SeqCst);}
    }
    fn end_claim(reg: &mut Registry)->Vec<Arc<Waits>>{reg.claim=None;vec![]}
    fn claim_ended(_:Vec<Arc<Waits>>){}
    pub mod ops{
        use super::*;
        fn publish_ready(){} // No pending submissions in this teardown harness.
        // UNMAP_ALL
        // DESTROY_WINDOW
        // RELEASE_TARGETS
        // GROUP_GONE
        // ROOM_OF
        // RELEASE_REMNANT
    }
    // EXIT_HOOKS
}
// Both the native allocator and quota/limits retain the backing; only the
// device boundary (receipt arrival) is modeled. No direct counter reset.
fn advance_device(){
    if CLOCK.with(Cell::get)>=COMPLETE_AT.with(Cell::get){
        for (serial,request) in RECEIPTS.with(|q|std::mem::take(&mut *q.borrow_mut())){
            drop(request);
            with_core(|c|c.sync_ended(serial,Some(Done{answer:0x60000000})));
        }
    }
}
fn now_ms()->u64{CLOCK.with(Cell::get)}
fn since(start:u64)->u64{now_ms()-start}
mod time {pub fn sleep_ms(n:u64)->Result<(),()>{crate::CLOCK.with(|c|c.set(c.get()+n));crate::advance_device();Ok(())}}
mod gpu_checks {
    pub struct Counters{pub resource_bytes:u64,pub resources:u64}
    pub fn counters()->Result<Counters,String>{Ok(crate::with_core(|c|Counters{
        resource_bytes:c.procs.get(&7).map_or(0,|p|p.quota.resource_bytes()),
        resources:c.procs.get(&7).map_or(0,|p|p.resources.len() as u64)}).unwrap())}
}
type CaseResult=Result<(),String>;
trait Cite<T>{fn cite(self,_:&str)->Result<T,String>;}
impl<T> Cite<T> for Result<T,String>{fn cite(self,_:&str)->Self{self}}
fn ensure(yes:bool,_:&str,why:&str)->CaseResult{if yes{Ok(())}else{Err(why.into())}}
fn b12_drain(gpu_baseline:gpu_checks::Counters)->CaseResult{
    // B12_DRAIN
    drain()
}
fn usage(owner:u64)->u64{
    let space=space_of(owner).unwrap();
    let mapping=space.read();
    let tables=space.tables();
    process::limits::mapped_bytes(&mapping,&tables)
}
use memory::address_space::{space_of,AddressSpace};
fn add_window(id:u64,holder:Option<u64>)->(u32,std::sync::Weak<Target>,std::sync::Weak<window::Tree>){
    add_window_sized(id,holder,128,64)
}
fn add_window_sized(id:u64,holder:Option<u64>,width:u32,height:u32)->(u32,std::sync::Weak<Target>,std::sync::Weak<window::Tree>){
    let buffers:Vec<_>=(0..3).map(|_|window::Buffer{mem:Target::new(7,width,height)}).collect();
    let front=Arc::downgrade(&buffers[1].mem);let rid=buffers[1].mem.resource();
    let mut bytes=vec![0;3*64*1024];bytes[64*1024..64*1024+16].copy_from_slice(b"published-tree!!");
    // A later, uncommitted tree is deliberately different from the front.
    bytes[2*64*1024..2*64*1024+16].copy_from_slice(b"pending-not-kept");
    let tree=Arc::new(window::Tree{bytes});let weak=Arc::downgrade(&tree);
    let space=space_of(7).unwrap();
    let mapping=space.write();
    let mapped=&mapping.vmas.0[0].bytes;
    mapped.set(mapped.get()+tree.bytes.len() as u64);
    let mut registry=window::REGISTRY.lock();
    let pending_remnants = registry.windows.len() + 1;
    registry.remnants.try_reserve(pending_remnants).unwrap();
    registry.windows.insert(id,window::Window{tree_addr:0,id,owner:7,holder,front:Some(1),buffers,tree,width,height,front_commit:42,waits:Default::default(),present:window::Present{shown:()},registered:true});
    (rid,front,weak)
}
fn end_gpu_owner(){with_core(|c|c.reclaim(7));space_of(7).unwrap().write().vmas.0[0].bytes.set(0);}
fn counts()->(usize,usize){(CONTEXT_DROPS.with(Cell::get),RESOURCE_DROPS.with(Cell::get))}
fn drain_receipts(){CLOCK.with(|c|c.set(COMPLETE_AT.with(Cell::get)));advance_device();}
fn stop_peer(){PROCESS.with(|p|p.borrow_mut().rows.get_mut(&9).unwrap().terminated=true);}
fn native_census()->String{let mut text=String::new();gk208::resource::write_ownership_census(&mut text).unwrap();text}
#[test]
fn last_thread_exit_and_kill_hooks_clean_handles_once(){
    let baseline=native_census();
    let (_,front,tree)=add_window(1,None);
    // First thread exits with a live peer: neither windows nor GPU handles end.
    window::thread_exit(7);
    assert_eq!(window::REGISTRY.lock().windows.len(),1);assert_eq!(counts(),(0,0));
    stop_peer();
    window::row_exit(process::ProcessId::new(7));
    end_gpu_owner();
    // Natural exit can follow the row-kill hook, and must be idempotent.
    window::thread_exit(7);end_gpu_owner();
    assert_eq!(counts(),(1,3));
    assert!(front.upgrade().is_none() && tree.upgrade().is_none());
    assert!(window::REGISTRY.lock().windows.is_empty());
    assert!(with_core(|c|c.procs.is_empty()&&c.resources.is_empty()&&c.contexts.is_empty()).unwrap());
    drain_receipts();assert_eq!(usage(7),0);assert_eq!(native_census(),baseline);
}
#[test]
fn exec_creates_no_remnant_and_new_image_has_independent_accounting(){
    let baseline=native_census();
    let (_,front,tree)=add_window(1,Some(8));
    // Exec commits its new address space before these production cleanup hooks.
    let old_space=space_of(7).unwrap();
    let old_limits=old_space.read().limits.clone();
    let old_usage=||process::limits::mapped_bytes(&old_space.read(),&old_space.tables());
    PROCESS.with(|p|p.borrow_mut().rows.get_mut(&7).unwrap().space=Arc::new(AddressSpace::new(7)));
    window::exec_done_current();end_gpu_owner();
    assert!(front.upgrade().is_none()&&tree.upgrade().is_none());
    assert!(window::REGISTRY.lock().remnants.is_empty());assert_eq!(counts(),(1,3));
    assert_eq!(usage(8),0);assert_eq!(old_limits.gpu_bytes.load(Ordering::Acquire),98_304,"old device receipts still own their charge");
    assert_eq!(old_usage(),98_304+196_608,"the retained old mapping still accounts for its tree");
    let target=Target::new(7,128,64);
    assert_eq!(usage(7),32_768);
    drain_receipts();assert_eq!(old_limits.gpu_bytes.load(Ordering::Acquire),0);
    assert_eq!(usage(7),32_768,"old receipts must not debit the new incarnation");
    drop(target);targets::release_context(7);end_gpu_owner();drain_receipts();
    assert_eq!(usage(7),0);assert_eq!(native_census(),baseline);
}
#[test]
fn sixteen_remnants_keep_only_published_front_and_release_all_charges(){
    let baseline=native_census();
    let mut weak:Vec<_>=(1..=16).map(|id|add_window(id,Some(8))).collect();
    stop_peer();window::row_exit(process::ProcessId::new(7));end_gpu_owner();drain_receipts();
    // A new owner incarnation reaches the per-holder remnant cap without
    // exceeding the 16-live-window limit of either incarnation.
    weak.push(add_window(17,Some(8)));
    window::thread_exit(7);end_gpu_owner();drain_receipts();
    assert_eq!(window::REGISTRY.lock().remnants.len(),16);
    assert_eq!(usage(8),16*(32_768+196_608));assert_eq!(usage(7),16*32_768);
    assert_eq!(counts(),(2,35),"private context handles must end even while remnants retain Targets");
    for (id,(_,front,tree)) in (1..=17).zip(&weak){
        if id==17 {assert!(front.upgrade().is_none()&&tree.upgrade().is_none());continue;}
        let reg=window::REGISTRY.lock();let r=reg.remnants.get(&id).unwrap();
        assert_eq!(r.commit_id,42);assert_eq!(r.tree_offset,64*1024);
        assert!(Arc::ptr_eq(r.pixels.as_ref().unwrap(),&front.upgrade().unwrap()));
        assert!(Arc::ptr_eq(&r.tree,&tree.upgrade().unwrap()));
        assert_eq!(&r.tree.bytes[r.tree_offset as usize..r.tree_offset as usize+16],b"published-tree!!");
    }
    let holder=window::Caller{tgid:8};
    for id in 1..=16 {window::ops::release_remnant(&holder,id).unwrap();}
    assert_eq!(usage(8),0);assert_eq!(counts(),(2,51));
    drain_receipts();assert_eq!(usage(7),0);assert_eq!(native_census(),baseline);
    assert!(weak.iter().all(|(_,f,t)|f.upgrade().is_none()&&t.upgrade().is_none()));
}
#[test]
fn holder_exit_releases_retained_targets(){
    let baseline=native_census();add_window(1,Some(8));stop_peer();
    window::thread_exit(7);end_gpu_owner();drain_receipts();
    assert_eq!(window::REGISTRY.lock().remnants.len(),1);
    window::ops::group_gone(8,true);
    assert!(window::REGISTRY.lock().remnants.is_empty());drain_receipts();
    assert_eq!(usage(8),0);assert_eq!(usage(7),0);assert_eq!(native_census(),baseline);
}
// Each program that ran and ended used to wake the compositor, whose scene it was never in.
#[test]
fn only_a_group_the_scene_knows_wakes_the_compositor(){
    let baseline=native_census();
    let wakes=|tgid,at_exit|{
        let before=window::scene::CHANGES.load(Ordering::SeqCst);
        window::ops::group_gone(tgid,at_exit);
        window::scene::CHANGES.load(Ordering::SeqCst)-before
    };
    add_window(1,Some(8));
    assert_eq!((wakes(9,false),wakes(9,true)),(0,0),"a group with no window");
    assert_eq!(wakes(7,true),1,"a window's owner");
    assert_eq!(window::REGISTRY.lock().remnants.len(),1);
    assert_eq!(wakes(8,true),1,"the holder of its remnant");
    window::REGISTRY.lock().snapshot=Some(window::Reserved{owner:9});
    assert_eq!(wakes(9,false),1,"the owner of the reserved scene");
    assert!(window::REGISTRY.lock().snapshot.is_none());
    end_gpu_owner();drain_receipts();assert_eq!(native_census(),baseline);
}
#[test]
fn hundred_native_window_destroys_use_b12_bounded_wait(){
    // Match the suite's warmup before taking its baseline: the process's
    // reusable private context survives window churn.
    let warm=Target::new(7,128,64);drop(warm);drain_receipts();
    let baseline=native_census();
    COMPLETE_AT.with(|t|t.set(50));
    let quota=with_core(|c|c.create_proc(7).unwrap().quota.clone()).unwrap();
    let gpu_baseline=gpu_checks::counters().unwrap();
    for id in 1..=100 {
        add_window(id,None);
        // A reader can outlive DESTROY. Its eventual plain drop leaves real
        // device receipts for the suite's asynchronous drain to observe.
        let pins:Vec<_>=window::REGISTRY.lock().windows[&id].buffers.iter()
            .map(|buffer|buffer.mem.clone()).collect();
        window::ops::destroy(&window::Caller{tgid:7},id).unwrap();
        drop(pins);
    }
    assert!(window::REGISTRY.lock().windows.is_empty());
    assert_eq!(quota.resource_bytes(),100*98_304);assert_eq!(usage(7),100*98_304);
    b12_drain(gpu_baseline).unwrap();
    assert_eq!(now_ms(),50,"must poll real delayed receipts through the shared B12 loop");
    assert_eq!(usage(7),0);assert_eq!(quota.resource_bytes(),0);
    assert_eq!(native_census(),baseline);
    targets::release_context(7);end_gpu_owner();
}
#[test]
fn b12_timeout_does_not_forge_completion_or_drop_charge(){
    let quota=with_core(|c|c.create_proc(7).unwrap().quota.clone()).unwrap();
    let baseline=gpu_checks::counters().unwrap();let target=Target::new(7,128,64);drop(target);
    COMPLETE_AT.with(|t|t.set(1_005));
    assert!(b12_drain(baseline).unwrap_err().contains("one second"));
    assert_eq!(now_ms(),1_000);assert_eq!(quota.resource_bytes(),32_768);assert_eq!(usage(7),32_768);
    drain_receipts();assert_eq!(usage(7),0);
    targets::release_context(7);end_gpu_owner();
}

#[test]
fn native_device_holds_outlive_window_and_unref_receipt(){
    let baseline=native_census();
    let target=Target::new(7,128,64);let id=target.resource();
    let hold=gk208::ce::with_resources(|r,_,_|r.hold(id)).unwrap();
    drop(target);drain_receipts();
    assert_eq!(usage(7),32_768,"native queued access must keep backing after the core unref receipt");
    let held=native_census();
    assert!(held.contains("entries=1"));assert!(held.contains("device_refs=2"));
    assert!(held.contains("backing_refs=1"));assert!(held.contains("dropped=true"));
    drop(hold);
    // The native request owner collects after releasing its access token.
    gk208::ce::with_resources(|r,a,io|r.reclaim(a,io)).unwrap();
    assert_eq!(usage(7),0);
    targets::release_context(7);end_gpu_owner();drain_receipts();
    assert_eq!(native_census(),baseline);
}

#[test]
fn owner_exit_retires_front_after_capture_ends_before_normal_replay_completion(){
    let baseline=native_census();
    let (id,front,tree)=add_window_sized(1,None,240,160);
    let backing=with_core(|c|c.resources[&id].backing.clone()).unwrap();
    assert_eq!(backing.count(),38);
    let pages:Vec<_>=(0..backing.count()).map(|i|backing.page_addr(i)).collect();
    gk208::ce::with_resources(|r,a,io|r.map_backing(a,io,id,&backing,&pages,backing.bytes() as u64)).unwrap();
    drop(backing);
    begin_capture(id);
    let dma=gk208::ce::with_resources(|r,_,_|r.hold(id)).unwrap();
    with_core(|c|{
        let ctx=*c.contexts.keys().next().unwrap();
        c.resources.get_mut(&id).unwrap().holds+=1;
        c.syncs.insert(903,SyncReq{ctx,holds:vec![id],reading:vec![id],..SyncReq::default()});
    });
    finish_capture(id);
    drop(dma);
    with_core(|c|c.sync_ended(903,Some(Done{answer:0x60000000})));
    assert!(!UNREFS.with(|seen|seen.borrow().contains(&id)),"live window target was unref'd before owner exit");
    stop_peer();window::row_exit(process::ProcessId::new(7));end_gpu_owner();
    let retained=with_core(|c|c.resources.get(&id).map(|r|(r.holds,r.writers,r.reading,r.dropped))).unwrap();
    assert!(retained.is_none(),"owner exit retained front {id}: {retained:?}; {}",native_census());
    assert_eq!(UNREFS.with(|seen|seen.borrow().iter().filter(|&&rid|rid==id).count()),1,"owner exit must issue the real native unref exactly once");
    assert!(front.upgrade().is_none()&&tree.upgrade().is_none());
    drain_receipts();assert_eq!(usage(7),0);assert_eq!(native_census(),baseline);
}
