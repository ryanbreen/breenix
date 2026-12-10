extern crate alloc;
use std::{cell::{Cell, RefCell}, ops::{Deref, DerefMut}, sync::{Mutex, MutexGuard}};
thread_local! {
    static LOCKED: Cell<bool> = const { Cell::new(false) };
    static FAIL: Cell<u8> = const { Cell::new(0) };
    static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
fn event(value: &str) { EVENTS.with(|e| e.borrow_mut().push(value.into())); }
fn locked() -> bool { LOCKED.with(Cell::get) }
fn fail(at: u8) -> bool { FAIL.with(|f| f.get() == at) }
macro_rules! serial_println {
    ($($arg:tt)*) => {{
        assert!(!crate::locked(), "presentation diagnostic exported under SESSION");
        crate::event(&format!($($arg)*));
    }};
}
pub(crate) use serial_println;
mod spin {
    pub struct Mutex<T>(std::sync::Mutex<T>);
    impl<T> Mutex<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
mod time { pub mod wakeup {
    pub fn stats() -> [u64; 3] { [u64::from(super::super::locked()), 2, 3] }
}}
mod window { pub mod pipeline {
    pub fn at(kind:u32, resource:u64, latch:u64, value:u64, other:u64) {
        assert!(matches!(kind,48|50));
        assert_eq!((latch,value,other), if resource==999 {(999,999,999)} else {(0,0,0)});
        assert_eq!(super::super::locked(), resource!=999);
    }
}}
mod presentation_trace {
    use crate::spin;
    // TRACE
}
mod present {
    #[derive(Clone, Copy)]
    pub struct Surface { pub resource:u32, pub address:u64, pub width:u32, pub height:u32,
        pub pitch:u32, pub block_height:u32, pub format:u32, pub dma:u32 }
    pub struct Receipt;
}
struct Registers(usize);
#[derive(Clone, Copy)] struct Range { start:u64, size:u64 }
struct Object { name:&'static str, range:Range }
struct Layout { objects:Vec<Object> }
#[derive(Clone, Copy)] struct Console { vram:u64, bytes:usize }
#[derive(Clone,Copy)] struct Mode {width:u32,height:u32}
const MODES:[Mode;2]=[Mode{width:1280,height:800},Mode{width:2560,height:1600}];
struct Session {modes:[Mode;2], pending_present:Option<present::Surface>, ready_present:Option<present::Receipt>,
    evo:native::Evo, registers:usize, console:Console, layout:Layout, mode:u32, scanout:Vec<u32> }
struct Owner(Mutex<Option<Session>>);
struct Guard<'a>(MutexGuard<'a, Option<Session>>);
impl Owner {
    fn lock(&self) -> Guard<'_> {
        let guard = self.0.lock().unwrap();
        assert!(!LOCKED.with(|v| v.replace(true)));
        event("lock");
        Guard(guard)
    }
}
impl Deref for Guard<'_> { type Target=Option<Session>; fn deref(&self)->&Self::Target { &self.0 } }
impl DerefMut for Guard<'_> { fn deref_mut(&mut self)->&mut Self::Target { &mut self.0 } }
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        LOCKED.with(|v| v.set(false)); event("unlock");
        // Force a new frame between session unlock and serial export.
        presentation_trace::record([999;16], 0, 999);
    }
}
static SESSION:Owner=Owner(Mutex::new(None));
struct ModeAttempt;
pub mod gpu_abi {
    // PHASES
    pub mod errno {pub const ENODEV:i64=19;}
    #[derive(Debug)] pub struct ModeReport {pub index:u32,pub phase:u32,pub reason:&'static str}
    impl ModeReport {
        pub fn refused(index:u32,errno:i64,phase:u32,_:u64,_:[u64;4],reason:&'static str)->Self {
            assert_eq!(errno,errno::ENODEV);
            Self{index,phase,reason}
        }
    }
}
mod native {
    use super::*;
    // RASTER_LATE
    pub struct Evo { pub head:u32, pub mode_attempt:Option<(u32,u32)> }
    impl Evo {
        pub fn begin_mode(&mut self,_:&mut Registers,index:u32) {
            assert!(locked());
            assert!(self.mode_attempt.replace((index,gpu_abi::mode_phase::DRAIN_FLIP)).is_none());
        }
        pub fn mode_phase(&mut self,_:&mut Registers,phase:u32) {
            assert!(locked());
            self.mode_attempt.as_mut().unwrap().1=phase;
        }
        pub fn end_mode(&mut self,_:&mut Registers,result:Result<(),&'static str>)->Result<ModeAttempt,gpu_abi::ModeReport> {
            assert!(locked());
            let (index,phase)=self.mode_attempt.take().unwrap();
            result.map(|()|ModeAttempt).map_err(|reason|gpu_abi::ModeReport{index,phase,reason})
        }
    }
    pub fn wait_present(_: &mut Evo, _: &mut Registers, _:present::Surface,_:u32)->Result<present::Receipt,&'static str> {
        assert!(locked()); event("drain"); Ok(present::Receipt)
    }
    pub fn present(_: &mut Evo, regs: &mut Registers, surface:present::Surface,mode:u32)->Result<present::Receipt,&'static str> {
        assert!(locked()); assert_eq!(regs.0,0); event("present");
        assert_eq!((surface.resource,surface.pitch,surface.block_height,surface.format,surface.dma),
            (u32::MAX,surface.width*4,0,0,1));
        assert!(surface.height>0);
        if fail(1) { return Err("presentation failed"); }
        let head=0; let receipt=present::Receipt;
        // NATIVE_TAIL
        Ok(receipt)
    }
}
mod display_evidence {
    use super::*;
    pub fn record(_: &mut Registers, _:u32, _:present::Surface, _:&present::Receipt,_:u32) {
        assert!(locked());
        for i in 0..10 { let mut row=[0;16]; row[0]=i; presentation_trace::record(row, 0, 0); }
        event("record");
    }
    pub fn transition(_: &mut Registers, _:u32, _:present::Surface, _:&present::Receipt,
        _:[u64;2], _:[u64;2], _: &str,_:u32)->Result<(),&'static str> {
        assert!(locked()); event("transition");
        if fail(2) { Err("transition failed") } else { Ok(()) }
    }
}
// MODE_FUNCTION
fn setup() {
    presentation_trace::dump();
    *SESSION.0.lock().unwrap()=Some(Session { modes:MODES,pending_present:Some(present::Surface {resource:7,address:100,
        width:1280,height:800,pitch:5120,block_height:0,format:0,dma:1}),ready_present:None,
        evo:native::Evo{head:0,mode_attempt:None},registers:0,console:Console{vram:200,bytes:100},
        layout:Layout{objects:vec![
            Object{name:"logical-mode",range:Range{start:100,size:100}},
            Object{name:"console",range:Range{start:200,size:100}},
        ]},
        mode:1,scanout:vec![7] });
    EVENTS.with(|e|e.borrow_mut().clear());
}
#[test] fn handback() {
    for fault in [0,1,2] {
        for index in [0,1] {
            setup(); FAIL.with(|f|f.set(fault));
            let result=set_mode(index);
            match fault {
                0 => assert!(result.is_ok()),
                1 | 2 => {
                    let Err(report)=result else {panic!("mode switch swallowed the injected failure")};
                    let expected=if fault==1 {(gpu_abi::mode_phase::RASTER,"presentation failed")}
                        else {(gpu_abi::mode_phase::RECORD,"transition failed")};
                    assert_eq!(report.index,index);
                    assert_eq!((report.phase,report.reason),expected);
                }
                _ => unreachable!(),
            }
            let events=EVENTS.with(|e|e.borrow().clone());
            assert_eq!(&events[..3],["lock","drain","present"]);
            let unlock=events.iter().position(|e|e=="unlock").unwrap();
            let exports=&events[unlock+1..];
            assert!(exports[0].starts_with("TIMER_WAKE requests=1 "),"wakeup stats were not snapshotted under SESSION");
            assert!(!exports.iter().any(|e|e.contains("resource=999")));
            if fault!=1 {
                let transition=events.iter().position(|e|e=="transition").unwrap();
                assert!(transition<unlock);
                assert_eq!(exports.iter().filter(|e|e.starts_with("GT710_PRESENT_EDGE ")).count(),8);
                assert!(exports.iter().any(|e|e.contains("seq=10 resource=9")));
            } else {
                assert_eq!(exports.len(),1,"failed presentation exported frame evidence");
            }
            EVENTS.with(|e|e.borrow_mut().clear());
            presentation_trace::dump();
            let next=EVENTS.with(|e|e.borrow().clone());
            assert!(next.iter().any(|e|e.contains("count=1 ")));
            assert!(next.iter().any(|e|e.contains("seq=1 resource=999")));
            let owner=SESSION.0.lock().unwrap(); let s=owner.as_ref().unwrap();
            if fault==0 { assert_eq!(s.mode,index); assert!(s.scanout.is_empty()); }
            else { assert_eq!(s.mode,1); assert_eq!(s.scanout,[7]); }
        }
    }
    setup();
    let Err(report)=set_mode(2) else {panic!("invalid mode accepted")};
    assert_eq!((report.index,report.phase,report.reason),(2,gpu_abi::mode_phase::DRAIN_FLIP,"invalid native logical mode"));
    EVENTS.with(|e|{
        let e=e.borrow();
        assert_eq!(&e[..3],["lock","drain","unlock"]);
        assert_eq!(e.len(),4);
        assert!(e[3].starts_with("TIMER_WAKE requests=1 "));
    });
    setup();
    *SESSION.0.lock().unwrap()=None;
    let Err(report)=set_mode(0) else {panic!("mode switch without an owner succeeded")};
    assert_eq!((report.index,report.phase,report.reason),(0,gpu_abi::mode_phase::DRAIN_FLIP,"native display owner absent"));
}
