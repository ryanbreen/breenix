#![allow(dead_code)] // Production present.rs includes unrelated surface APIs.
extern crate alloc;
use std::collections::BTreeMap;
#[path="@ROOT@/kernel/src/gpu/gk208/present.rs"] mod present;
mod gpu_abi { // PHASES
}
mod signal {
 use std::cell::Cell;
 thread_local! {static NOW:Cell<u64>=const{Cell::new(0)};}
 pub fn monotonic_nanos()->u64 { NOW.with(|now|{let at=now.get();now.set(at+100_000);at}) }
}
struct Registers { words:BTreeMap<usize,u32>, updates:usize, acks:usize, acknowledge:bool, fail_complete:bool, fail_finish:bool, delays:usize, ready_after:usize }
impl Registers {fn read(&self,r:usize)->u32{*self.words.get(&r).unwrap_or(&0)}fn delay_us(&mut self,_:u32){self.delays+=1;}}
#[derive(Clone,Copy)]
struct PendingPresentation {resource:u32,acknowledged:Option<u32>,restoring:bool,last_negative:Option<(u64,u32,u32)>}
struct Evo {frame_pixels:u64,pixel_hz:u64,head:u32,sor:u32,total:u64,push:u64,put:u32,notifier:u64,limits:(),coefficients:(),scripts:[Vec<()>;4],pending_presentation:Option<PendingPresentation>,raster_known:bool,latch_phase:Option<u16>}
impl Evo {
 // PRESENTATION_ATTEMPTS
 // This fixture starts on an already programmed, admitted 1280x800 raster.
 fn select_raster(&mut self,r:&mut Registers,s:present::Surface,mode:u32)->Result<bool,&'static str>{
  if mode!=0 || (s.width,s.height)!=(1280,800){return Err("surface differs from selected mode");}
  assert_eq!((r.read(0x64041c),r.read(0x640420)),(0,1280|800<<16));
  assert!(self.raster_known);
  Ok(false)
 }
 fn mode_phase(&mut self,_:&mut Registers,_:u32){} // No SET_MODE attempt is open.
 fn mode_error(&mut self,_:&mut Registers,_:&'static str){}
 fn start_clock(&mut self,_:&Registers)->Result<(),&'static str>{Ok(())}
 fn record_presentation(&mut self,_:&Registers,_:u32)->Result<(),&'static str>{Ok(())}
 fn arm_presentation(&mut self,_:&Registers,resource:u32)->Result<(),&'static str>{
  if self.pending_presentation.is_some_and(|p|p.acknowledged.is_none()){return Err("native presentation already pending");}
  self.pending_presentation=Some(PendingPresentation{resource,acknowledged:None,restoring:false,last_negative:None});Ok(())
 }
 fn finish_presentation(&mut self,r:&Registers,resource:u32)->Result<bool,&'static str>{
  assert_eq!(self.pending_presentation.unwrap().resource,resource);
  if r.fail_finish {return Err("bad raster");}
  if r.delays<r.ready_after{return Ok(false);}
  self.pending_presentation=None;Ok(true)
 }
}
mod modeset {
 pub trait Io {fn read(&mut self,reg:usize)->u32;}
 impl Io for super::Registers {
  fn read(&mut self,reg:usize)->u32{super::Registers::read(self,reg)}
 }
 // VIEWPORT
 pub fn wait(_: &mut super::Registers,_:usize,_:u32,_:u32)->Result<(),&'static str>{Ok(())}
 pub fn publish(_: &mut super::Registers,_:u32)->Result<(),&'static str>{Ok(())}
}
mod cost {pub enum Slot{Evo}pub fn phase(_:Slot){}}
mod memx_display {
 #[derive(Clone,Copy)]pub struct Health;
 impl Health {pub fn read(_: &mut super::Registers,_:u32,_:u32)->Self{Self}pub fn check(&self)->Result<(),&'static str>{Ok(())}}
}
mod display_evidence {pub fn record(_: &mut super::Registers,_:u32,_:super::present::Surface,_:&super::present::Receipt,_:u32){}}
mod native {
 use super::*;
 // PATIENCE
 fn presentation_sample(r:&Registers,head:u32,patience:u64)->Result<(u64,u32,u32),&'static str>{
  assert_eq!((head,patience),(0,RASTER_PATIENCE_NS));
  Ok((signal::monotonic_nanos(),r.read(0x616340),r.read(0x616344)))
 }
 static MEMX_PRESENT_PHASE:core::sync::atomic::AtomicU32=core::sync::atomic::AtomicU32::new(0);
 static MEMX_CLEAR_AVAILABLE:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
 fn memx_health_record(_: &str,_:&str,_:u32,_:u32,_:memx_display::Health){}
 fn memx_pending_check(_: &mut Registers,_:u32,_:u32,_:memx_display::Health)->((),Result<(),&'static str>){((),Ok(()))}
 fn write_words(r:&mut Registers,_:u64,a:u64,w:&[u32])->Result<(),&'static str>{for(i,&v)in w.iter().enumerate(){r.words.insert(a as usize+i*4,v);}Ok(())}
 fn read_word(r:&mut Registers,_:u64,a:u64)->Result<u32,&'static str>{Ok(r.read(a as usize))}
 fn submit(r:&mut Registers,_:u64,_:u64,p:&mut u32,m:&[(u32,u32)])->Result<(),&'static str>{
  r.updates+=1;*p+=m.len() as u32*8;
  for &(a,v)in m {if a>=0x400{r.words.insert(0x640000+a as usize,v);r.words.insert(0x660000+a as usize,v);}}
  Ok(()) // UPDATE is consumed, but the display notifier has not latched.
 }
 fn complete(r:&mut Registers,t:u64,a:u64,l:&(),c:&(),route:(u32,u32,bool,bool),scripts:&[Vec<()>;4])->Result<u32,&'static str>{
  let value=completion(r,t,a,l,c,route,scripts,false)?;
  if value&1==1{Ok(value)}else{Err("not latched")}
 }
 fn completion(r:&mut Registers,_:u64,a:u64,_:&(),_:&(),route:(u32,u32,bool,bool),_:&[Vec<()>;4],wait:bool)->Result<u32,&'static str>{
  assert_eq!(route,(0,0,true,true));assert!(!wait);
  if r.fail_complete{return Err("notifier timeout");}
  Ok(r.read(a as usize))
 }
 fn acknowledge(_: &mut Evo,r:&mut Registers)->Result<u32,&'static str>{r.acks+=1;if r.acknowledge{Ok(0xcafe0001)}else{Err("withheld fresh ack")}}
 // PRESENT_INNER
 // WAIT_PRESENT
 fn present_latched(e:&mut Evo,r:&mut Registers,s:present::Surface,_:u32)->Result<Option<present::Receipt>,&'static str>{if !e.finish_presentation(r,s.resource)?{return Ok(None);} present::receipt(&mut MockRead(r),e.head,s,1).map(Some)}
 struct MockRead<'a>(&'a mut Registers);
 impl present::Io for MockRead<'_>{fn clear_notifier(&mut self)->Result<(),&'static str>{unreachable!()}fn submit(&mut self,_:&[(u32,u32)])->Result<(),&'static str>{unreachable!()}fn complete(&mut self)->Result<u32,&'static str>{unreachable!()}fn read(&mut self,r:usize)->u32{self.0.read(r)}}
 pub fn sync(e:&mut Evo,r:&mut Registers,s:present::Surface)->Result<Option<present::Receipt>,&'static str>{present_inner(e,r,s,true,0,false)}
 pub fn run(e:&mut Evo,r:&mut Registers,s:present::Surface)->Result<Option<present::Receipt>,&'static str>{present_inner(e,r,s,false,0,false)}
}
fn setup()->(Evo,Registers,present::Surface){
 let s=present::Surface{resource:71,address:0x12340000,width:1280,height:800,pitch:5120,block_height:0,format:0,dma:1};
 let mut r=Registers{words:BTreeMap::from([(0x64041c,0),(0x640420,1280|800<<16)]),updates:0,acks:0,acknowledge:true,fail_complete:false,fail_finish:false,delays:0,ready_after:0};
 let view=modeset::Viewport::for_raster(1280,800,1280,800).unwrap().methods(0).unwrap();
 for &(m,v)in s.methods(0).unwrap()[..5].iter().chain(&view){for bank in [0x640000,0x660000]{r.words.insert(bank+m as usize,v);}}
 (Evo{frame_pixels:1_000_000,pixel_hz:60_000_000,head:0,sor:0,total:1<<30,push:0x2000,put:0,notifier:0x1000,limits:(),coefficients:(),scripts:std::array::from_fn(|_|vec![]),pending_presentation:None,raster_known:true,latch_phase:Some(700)},r,s)
}
#[test]fn retained_refresh_does_not_schedule_a_redundant_flip(){
 let(mut e,mut r,s)=setup();
 for _ in 0..950 {
  // G2/G26 amendment 2: ordinary PRESENT returns the fresh acknowledgement;
  // W17's separate content timestamp still awaits the next edge.
  let receipt=native::run(&mut e,&mut r,s).unwrap().expect("ordinary retained PRESENT waited for the content timestamp");
  assert_eq!(receipt.active,receipt.armed);
  assert_eq!(receipt.notifier,0xcafe0001);
  assert_eq!(e.pending_presentation.as_ref().unwrap().acknowledged,Some(0xcafe0001));
  assert!(e.finish_presentation(&r,s.resource).unwrap());
 }
 assert_eq!(r.acks,950);assert_eq!(r.updates,0);
}
#[test]fn retained_refresh_refuses_a_missing_fresh_device_ack(){
 let(mut e,mut r,s)=setup();r.acknowledge=false;
 assert!(native::run(&mut e,&mut r,s).is_err(),"stale latched state replaced a fresh acknowledgement");
}
#[test]fn changed_surface_or_viewport_remains_a_real_pending_flip(){
 for mismatch in [0x640460,0x660460,0x6404c0,0x6604c0] {
  let(mut e,mut r,s)=setup();r.words.insert(mismatch,0);
  assert!(native::run(&mut e,&mut r,s).unwrap().is_none());
  assert_eq!((r.updates,r.acks),(1,0));assert_eq!(r.read(e.notifier as usize),0);
  let pending=e.pending_presentation.unwrap();
  assert_eq!((pending.resource,pending.acknowledged,pending.restoring),(s.resource,None,false));
 }
}

#[test]fn errors_after_arming_release_the_slot(){
 for finish in [false,true] {
  let(mut e,mut r,s)=setup();
  r.fail_finish=finish;r.fail_complete=!finish;
  if !finish{r.words.insert(0x640460,0);}
  assert!(native::sync(&mut e,&mut r,s).is_err());
  assert!(e.pending_presentation.is_none(),"failed synchronous presentation poisoned the slot");
  r.fail_finish=false;r.fail_complete=false;
  assert!(native::run(&mut e,&mut r,s).unwrap().is_some());
 }
}
#[test]fn slow_modes_wait_for_two_edges_and_timeouts_release_the_slot(){
 for hz in [24,30,60] {
  let(mut e,mut r,s)=setup();e.pixel_hz=e.frame_pixels*hz;
  r.ready_after=(20_000/hz) as usize; // two periods in 100us steps
  assert!(native::sync(&mut e,&mut r,s).is_ok(),"{hz} Hz timed out before two edges");
 }
 let(mut e,mut r,s)=setup();r.ready_after=usize::MAX;
 assert!(native::sync(&mut e,&mut r,s).is_err());
 assert!(e.pending_presentation.is_none(),"latch timeout poisoned the slot");
}
#[test]fn console_drain_errors_release_the_slot(){
 for notifier in [true,false] {
  let(mut e,mut r,s)=setup();e.arm_presentation(&r,s.resource).unwrap();
  r.fail_complete=notifier;r.fail_finish=!notifier;
  assert!(native::wait_present(&mut e,&mut r,s,0).is_err());
  assert!(e.pending_presentation.is_none(),"failed console drain poisoned the slot");
 }
}
