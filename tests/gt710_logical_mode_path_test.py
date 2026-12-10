"""Execute the native EVO mode transaction and high-console aperture setup."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/'tests'))
from gt710_gr_live_unwind_test import item


def run_fixture(fixture, name):
    priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        source = path / f'{name}.rs'
        source.write_text(fixture.replace('@ROOT@', str(ROOT)))
        abi = path / 'libgpu_abi.rlib'
        subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', '--crate-name', 'gpu_abi',
            '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'), '-o', str(abi)], check=True)
        subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', '--extern', f'gpu_abi={abi}',
            str(source), '-o', str(path / name)], check=True)
        subprocess.run([str(path / name)], check=True)


class LogicalModePath(unittest.TestCase):
    def test_viewport_is_in_the_notified_update_and_high_console_avoids_userd(self):
        native=(ROOT/'kernel/src/gpu/gk208/native.rs').read_text()
        present=item(native,'pub(in crate::gk208) fn present(').replace('pub(in crate::gk208)','').replace('super::present::','present::').replace('super::display_evidence::','display_evidence::').replace('super::cost::','cost::')
        inner=item(native,'fn present_inner(').replace('super::present::','present::').replace('super::cost::','cost::').replace('super::memx_display::','memx_display::').replace('super::display_evidence::','display_evidence::')
        raster=(item(native,'    fn submit_mode(')+'\n'+item(native,'    fn select_raster(')+'\n'+item(native,'    fn apply_raster(')).replace('super::present::','present::')
        trace_state = item(native, 'struct ModeTrace').replace('super::mode_attempt::', 'mode_attempt::')
        trace_methods = '\n'.join(item(native, marker) for marker in [
            'pub(in crate::gk208) fn begin_mode(', 'pub(in crate::gk208) fn mode_state(',
            'pub(in crate::gk208) fn mode_phase(', 'fn mode_error(', 'pub(in crate::gk208) fn end_mode(',
        ]).replace('pub(in crate::gk208) ', '').replace('super::mode_attempt::', 'mode_attempt::')
        raster += '\n' + trace_methods
        present += '\n' + inner + '\n' + item(native,'pub(in crate::gk208) fn restore_accepted(').replace('pub(in crate::gk208)','').replace('super::present::','present::')
        console=item(native,'pub(super) fn logical_console(').replace('pub(super)','').replace('crate::memory::map_mmio','host_map').replace('crate::console::display::linear::map_native_write_combining','host_wc').replace('super::present::','present::').replace('super::vm::TABLE_BYTES','vm::TABLE_BYTES').replace('super::display_evidence::','display_evidence::')
        binding=item(native,'pub fn console_binding(').replace('pub fn','fn').replace('surface: &ConsoleSurface','surface: &ConsoleSurface, regs: &mut Registers').replace('    let mut regs = Registers(surface.regs);','').replace('view.verify(&mut regs,','view.verify(regs,')
        process=(ROOT/'kernel/src/gpu/gk208/ce/process.rs').read_text()
        switch=item(process,'pub(crate) fn set_mode(')
        selection=item(switch,'        let surface={') + ';'
        selection=selection.replace('super::super::present::','present::')
        patience = next(line for line in native.splitlines() if line.startswith('const RASTER_PATIENCE_NS:'))
        fixture=r'''
#![allow(dead_code)] // Production modules include hardware APIs outside this fixture.
#![feature(allocator_api)]
extern crate alloc;
#[macro_export] macro_rules! serial_println {($($arg:tt)*)=>{let _=format!($($arg)*);};}
use std::collections::BTreeMap;
#[path="@ROOT@/kernel/src/gpu/gk208/edid.rs"] mod edid;
#[path="@ROOT@/kernel/src/gpu/gk208/modeset.rs"] mod modeset;
#[path="@ROOT@/kernel/src/gpu/gk208/memory.rs"] mod memory;
#[path="@ROOT@/kernel/src/gpu/gk208/present.rs"] mod present;
#[path="@ROOT@/kernel/src/gpu/gk208/vm.rs"] mod vm;
#[path="@ROOT@/kernel/src/gpu/gk208/mode_attempt.rs"] mod mode_attempt;
#[derive(Default)] struct Registers {r:BTreeMap<usize,u32>,vram:BTreeMap<u64,u32>,staged:Vec<(u32,u32)>,stale:bool,updates:usize}
impl Registers {
 fn read(&self,r:usize)->u32 {if (0x700000..0x800000).contains(&r) {
  *self.vram.get(&((u64::from(*self.r.get(&0x1700).unwrap_or(&0))<<16)+(r-0x700000) as u64)).unwrap_or(&0)
 } else {*self.r.get(&r).unwrap_or(&0)}}
 fn delay_us(&mut self,_:u32){}
 fn write(&mut self,r:usize,v:u32) {if (0x700000..0x800000).contains(&r) {
  self.vram.insert((u64::from(self.read(0x1700))<<16)+(r-0x700000) as u64,v);
 } else {self.r.insert(r,v);if r==0x640000 {self.r.insert(0x640004,v);}}}
}
impl modeset::Io for Registers {
 fn read(&mut self,r:usize)->u32 {Registers::read(self,r)}
 fn write(&mut self,r:usize,v:u32){Registers::write(self,r,v)}
 fn delay_us(&mut self,_:u32){}
}
impl memory::Access for Registers {
 fn read(&mut self,r:usize)->u32 {Registers::read(self,r)}
 fn write(&mut self,r:usize,v:u32){Registers::write(self,r,v)}
}
mod cost {
 pub enum Slot { Evo }
 pub fn phase(_:Slot) {}
}
// Retained same-mode updates use a separate capabilities acknowledgement.
fn acknowledge(_: &mut Evo, _: &mut Registers)->Result<u32,&'static str>{Ok(1)}
mod display_evidence {
 pub fn record(_: &mut super::Registers,_:u32,_:super::present::Surface,_:&super::present::Receipt,_:u32){}
 pub fn transition(_: &mut super::Registers,_:u32,s:super::present::Surface,r:&super::present::Receipt,
  allocation:[u64;2],console:[u64;2],event:&'static str,mode:u32)->Result<u64,&'static str>{
  assert_eq!(mode,1);assert_eq!(event,"handoff");assert_eq!(allocation,console);assert_eq!(allocation,[s.address,5242880]);
  assert_eq!(r.active,r.armed);Ok(1)
 }
}
#[derive(Clone)] struct RasterMode {timing:edid::Timing,pll:modeset::Pll,scripts:[Vec<modeset::Op>;4]}
struct Evo {raster_known:bool,modes:Vec<(u32,u32,u32)>,surfaces:[memory::Range;2],rasters:Vec<RasterMode>,protocol:u32,clock:Option<()>,latch_phase:Option<()>,last_presentation:Option<()>,frame_pixels:u64,pixel_hz:u64,head:u32,sor:u32,total:u64,push:u64,put:u32,notifier:u64,limits:(),coefficients:modeset::Pll,scripts:[Vec<modeset::Op>;4],pending_presentation:Option<PendingPresentation>,mode_trace:Option<ModeTrace>}
#[derive(Clone,Copy)] struct PendingPresentation {resource:u32,acknowledged:Option<u32>,restoring:bool,last_negative:Option<(u64,u32,u32)>}
// TRACE_STATE
impl Evo {
 // RASTER
 fn start_clock(&mut self,_:&Registers)->Result<(),&'static str>{Ok(())}
 fn arm_presentation(&mut self,_:&Registers,resource:u32)->Result<(),&'static str>{self.pending_presentation=Some(PendingPresentation{resource,acknowledged:None,restoring:false,last_negative:None});Ok(())}
 fn finish_presentation(&mut self,_:&Registers,_:u32)->Result<bool,&'static str>{self.pending_presentation=None;Ok(true)}
 fn record_presentation(&mut self,_:&Registers,_:u32)->Result<(),&'static str>{Ok(())}
 fn presentation_attempts(&self)->u64{1}
}
mod signal {pub fn monotonic_nanos()->u64{100}}
// RASTER_PATIENCE
fn presentation_sample(regs: &Registers, head: u32, patience_ns: u64)->Result<(u64,u32,u32),&'static str>{
 assert_eq!((head,patience_ns),(0,20_000_000));
 Ok((signal::monotonic_nanos(),regs.read(0x616340),regs.read(0x616344)&0xffff))
}
fn completion(r:&mut Registers,total:u64,notifier:u64,limits:&(),pll:&modeset::Pll,head:(u32,u32,bool,bool),scripts:&[Vec<modeset::Op>;4],_:bool)->Result<u32,&'static str>{complete(r,total,notifier,limits,pll,head,scripts)}
static MEMX_PRESENT_PHASE:core::sync::atomic::AtomicU32=core::sync::atomic::AtomicU32::new(0);
static MEMX_CLEAR_AVAILABLE:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
mod memx_display {
 #[derive(Clone,Copy)]pub struct Health;
 impl Health {pub fn read(_: &mut super::Registers,_:u32,_:u32)->Self{Self}pub fn check(&self)->Result<(),&'static str>{Ok(())}}
}
fn memx_health_record(_: &str,_:&str,_:u32,_:u32,_:memx_display::Health){}
fn memx_pending_check(_: &mut Registers,_:u32,_:u32,_:memx_display::Health)->((),Result<(),&'static str>){((),Ok(()))}
#[derive(Clone,Copy)] struct ConsoleSurface {pointer:usize,bytes:usize,width:usize,height:usize,pitch:usize,vram:u64,phys:u64,regs:usize,head:u32,firmware_baseline:u64,logical:bool}
fn host_map(_:u64,n:usize)->Result<usize,&'static str>{assert_eq!(n,32<<20);Ok(Box::leak(vec![0u32;n/4].into_boxed_slice()).as_mut_ptr() as usize)}
fn host_wc(_:u64,n:u64)->Result<(),&'static str>{assert!(n>=32<<20);Ok(())}
fn write_words(r:&mut Registers,_:u64,a:u64,words:&[u32])->Result<(),&'static str>{for (i,&w) in words.iter().enumerate(){r.vram.insert(a+i as u64*4,w);}Ok(())}
fn read_word(r:&mut Registers,_:u64,a:u64)->Result<u32,&'static str>{Ok(*r.vram.get(&a).unwrap_or(&0))}
fn submit(r:&mut Registers,_:u64,_:u64,put:&mut u32,m:&[(u32,u32)])->Result<(),&'static str>{
 assert_eq!(&m[m.len()-2..],&[(0x84,0x80000000),(0x80,0)]);
 if m.iter().any(|&(a,_)|a==0x468) {
 let input=m.iter().find(|&&(a,_)|a==0x468).unwrap().1;
 assert!(m.iter().any(|&(a,_)|a==0x4b8) ||
  (r.read(0x6404b8)==input && r.read(0x6604b8)==input));
 assert!(m.iter().any(|&(a,_)|a==0x4c0) || r.read(0x6404c0)==r.read(0x6604c0));
 }
 r.staged=m.to_vec();*put+=(m.len()+usize::from(m.last().is_some_and(|&(method,_)|method==0x80))) as u32*8;r.r.insert(0x640004,*put);Ok(())
}
fn complete(r:&mut Registers,_:u64,_:u64,_:&(),_:&modeset::Pll,_:(u32,u32,bool,bool),_:&[Vec<modeset::Op>;4])->Result<u32,&'static str>{
 r.updates+=1;for &(m,v) in &r.staged {r.r.insert(0x640000+m as usize,v);if !(r.stale && m==0x4b8) {r.r.insert(0x660000+m as usize,v);}} Ok(1)
}
// PRESENT
// CONSOLE
// BINDING
struct Session {console:ConsoleSurface,layout:memory::Layout,modes:[Mode;3]}
use gpu_abi::Mode;
fn selected(index:u32,s:&Session)->Result<present::Surface,&'static str>{
// SELECTION
 Ok(surface)
}
fn hardware()->(Registers,Evo){
 let mut r=Registers::default();for (a,v) in [(0x64041c,359|40<<16),(0x640420,1639|1064<<16),(0x616308,1),(0x61c004,1),(0x100c80,0x10000|0x8000)]{r.r.insert(a,v);}
 let hex=include_str!("@ROOT@/tests/fixtures/gt710-edid/lcd17-19.hex").trim();
 let bytes:Vec<_>=(0..hex.len()).step_by(2).map(|i|u8::from_str_radix(&hex[i..i+2],16).unwrap()).collect();
 let rasters=edid::parse(&bytes).unwrap().into_iter().map(|timing|RasterMode{timing,
 pll:modeset::Pll{n:1,fraction:0,m:1,p:1},scripts:std::array::from_fn(|_|vec![])}).collect();
 (r,Evo{raster_known:true,modes:vec![(1024,768,1),(1280,1024,1),(2560,2048,2)],rasters,protocol:1,clock:None,latch_phase:None,last_presentation:None,frame_pixels:0,pixel_hz:0,surfaces:[memory::Range{start:0x8000000,size:1280*1024*4};2],head:0,sor:0,total:1<<30,push:0x10000,put:0,notifier:0x11000,limits:(),coefficients:modeset::Pll{n:1,fraction:0,m:1,p:1},scripts:std::array::from_fn(|_|vec![]),pending_presentation:None,mode_trace:None})
}
fn main(){
 for (index,(w,h)) in [(1024,768),(1280,1024),(2560,2048)].into_iter().enumerate() {
  let (mut r,mut e)=hardware();let s=present::Surface{resource:1,address:0x1000000,width:w,height:h,pitch:w*4,block_height:0,format:0,dma:1};
  present(&mut e,&mut r,s,index as u32).unwrap();assert_eq!(r.updates,if w==1024 {3}else{1});
  assert_eq!(r.read(0x6604b8),w|h<<16);
  let (rw,rh)=if w==2560 {(1280,1024)}else{(w,h)};
  assert_eq!(r.read(0x6604c0),rw|rh<<16);
  let blank=r.read(0x64041c);let end=r.read(0x640420);
  assert_eq!(((end&0xffff)-(blank&0xffff),(end>>16)-(blank>>16)),(rw,rh));
  let (mut r,mut e)=hardware();r.stale=true;e.begin_mode(&mut r,index as u32);
  let reason=present(&mut e,&mut r,s,index as u32).err().expect("stale armed viewport passed");
  let report=e.end_mode(&mut r,Err(reason)).err().expect("failed mode lacked a refusal");
  assert_eq!((report.index,report.errno,report.reason()),(index as u32,gpu_abi::errno::EIO,reason));
 }
 let (mut r,mut e)=hardware();e.put=1900;r.r.insert(0x640004,1900);
 let low=present::Surface{resource:9,address:0x1000000,width:1024,height:768,pitch:4096,block_height:0,format:0,dma:1};
 present(&mut e,&mut r,low,0).unwrap();
 assert_eq!(r.vram[&(e.push+1900+(modeset::detach_methods(0,0).unwrap().len() as u64+3)*8)],0x20000000,"mode switch failed to wrap owned push page");
 assert!(e.put<1900);
 let high=present::Surface{width:2560,height:2048,pitch:10240,..low};
 present(&mut e,&mut r,high,2).unwrap();
 assert_eq!(r.read(0x6604b8),2560|2048<<16);
 assert_eq!(r.read(0x6604c0),1280|1024<<16);
 for (w,h) in [(1280,800),(2560,1600),(640,480)] {
  let (mut r,mut e)=hardware();let s=present::Surface{resource:1,address:0x1000000,width:w,height:h,pitch:w*4,block_height:0,format:0,dma:1};
  assert!(present(&mut e,&mut r,s,1).is_err());
 }
 // A restored saved frame is viewed on the owner's selected raster. Public
 // Client submission still requires exact logical extent, including after restoration.
 let (mut r,mut e)=hardware();
 let low=present::Surface{resource:9,address:0x1000000,width:1024,height:768,pitch:4096,block_height:0,format:0,dma:1};
 present(&mut e,&mut r,low,0).unwrap();
 let saved=present::Surface{resource:11,width:1280,height:1024,pitch:5120,..low};
 assert!(present(&mut e,&mut r,saved,0).is_err());
 restore_accepted(&mut e,&mut r,saved,0).unwrap();
 complete(&mut r,e.total,e.notifier,&e.limits,&e.coefficients,(e.head,e.sor,true,true),&e.scripts).unwrap();
 assert_eq!(r.read(0x6404b8),1024|768<<16);
 assert_eq!(r.read(0x6604c0),1024|768<<16);
 let blank=r.read(0x64041c);let end=r.read(0x640420);
 assert_eq!(((end&0xffff)-(blank&0xffff),(end>>16)-(blank>>16)),(1024,768));
 assert_eq!(r.read(0x640468),1280|1024<<16);
 assert!(present(&mut e,&mut r,saved,0).is_err());
 let (mut r,mut e)=hardware();let mut layout=memory::Layout::new(1<<30,&[],1280,1024).unwrap();
 let old=ConsoleSurface{pointer:0x10010000,phys:0x20010000,bytes:1280*1024*4,width:1280,height:1024,pitch:5120,vram:layout.objects[0].range.start,regs:0,head:0,firmware_baseline:9,logical:false};
 let instance=layout.objects[4].range.start;
 let slot=instance+0x4000+(((8<<20)-4096)/4096)*8;r.vram.insert(slot,0x1234);
 let modes=[Mode{width:1024,height:768,scale:1,reserved:0},Mode{width:1280,height:1024,scale:1,reserved:0},Mode{width:2560,height:2048,scale:2,reserved:0}];
 let high=logical_console(&mut r,&mut layout,&mut e,old,0x10000000,128<<20,&modes).unwrap();
 assert_eq!((high.width,high.height,high.pitch,high.bytes),(1280,1024,5120,5242880));
 let low=layout.objects.iter().find(|o|o.name=="logical-mode").unwrap().range;
 assert_eq!(low.size,1024*768*4);assert_ne!(low.start,layout.objects[1].range.start);
 assert!(!old.logical);assert!(high.logical);assert_eq!(high.phys,0x21000000);assert_eq!(high.firmware_baseline,9);
 console_binding(&high,&mut r).unwrap();
 r.r.insert(0x6604b8,1024|768<<16);
 assert!(console_binding(&high,&mut r).is_err(),"console accepted low armed mode");
 r.r.insert(0x6604b8,1280|1024<<16);
 assert_eq!(r.vram[&slot],0x1234,"high console overwrote USERD PTE");
 assert_eq!(r.vram[&(instance+0x2208)],(32<<20)-1);
 // G2: vmmgk104.c's 128 MiB PDE coverage, also vm.rs COVERAGE=1<<27.
 let table=layout.objects.iter().find(|o|o.name=="bar1-table").unwrap().range;
 assert_eq!(table.size,vm::TABLE_BYTES);
 assert_eq!(r.vram[&(instance+0x3004)],(table.start>>8) as u32|1);
 assert_eq!(r.vram[&(table.start+(((8<<20)-4096)/4096)*8)],0x1234);
 for i in [0,640,1279] {let at=table.start+((16<<20)/4096+i)*8;
  assert_eq!(r.vram[&at],((high.vram+i*4096)>>8) as u32|1);
 }
 assert_eq!(r.vram[&(table.start+((32<<20)/4096-1)*8)],0);
 unsafe {assert_eq!(*(high.pointer as *const u32),0xff000000);assert_eq!(*((high.pointer+high.bytes-4) as *const u32),0xff000000);}
 assert!(logical_console(&mut r,&mut layout,&mut e,old,0x10000000,16<<20,&modes).is_err());
 let session=Session{console:high,layout,modes};
 for (index,w,h,pitch) in [(0,1024,768,4096),(1,1280,1024,5120),(2,2560,2048,10240)] {
  let surface=selected(index,&session).unwrap();
  assert_eq!((surface.width,surface.height,surface.pitch),(w,h,pitch));
  let allocation=session.layout.objects.iter().find(|o|o.range.start==surface.address).unwrap().range;
  assert_eq!(allocation.size,u64::from(pitch*h));
 }

}
'''.replace('// RASTER_PATIENCE',patience).replace('// PRESENT',present).replace('// RASTER',raster).replace('// CONSOLE',console).replace('// BINDING',binding).replace('// SELECTION',selection).replace('// TRACE_STATE',trace_state)
        run_fixture(fixture, 'modes')
    def test_mode_hook_publishes_only_confirmed_switches(self):
        source=(ROOT/'kernel/src/gpu/display.rs').read_text()
        function='\n'.join(item(source, marker) for marker in [
            'pub(super) fn set_mode(', 'fn activate_mode_report(',
        ]).replace('pub(super)','').replace('#[cfg(target_arch = "x86_64")]','').replace('super::arch::','arch::')
        function = function.replace('            #[cfg(target_arch = "aarch64")]\n            { c.display.mode = a.index; }', '')
        fixture=r'''
use std::{cell::RefCell,sync::atomic::{AtomicBool,AtomicU32,Ordering}};
use gpu_abi::{self as abi, Plain, errno::{EINTR, EINVAL, EIO, ENODEV, EPERM}};
#[allow(dead_code)] // Clock profiling methods do not enter the mocked hardware boundary.
#[path="@ROOT@/kernel/src/gpu/gk208/mode_attempt.rs"] mod mode_attempt;
#[macro_export] macro_rules! serial_println { ($($arg:tt)*) => {{
    assert!(!ACTIVE.load(Ordering::Acquire), "diagnostics ran under the transition");
    let _ = format!($($arg)*);
}}; }
static FAIL:AtomicBool=AtomicBool::new(false);
static CALLED:AtomicU32=AtomicU32::new(0);static ENABLED:AtomicBool=AtomicBool::new(false);
static ACTIVE:AtomicBool=AtomicBool::new(false);
struct Owner{mode:u32} struct Display{modes:[();3],mode:u32,stack:Vec<Owner>,known:bool,outstanding:u32}
struct Core{display:Display,retired:u32}
impl Core {fn native_console_restored(&mut self){self.retired+=1;self.display.known=true;}}
thread_local!{static CORE:RefCell<Core>=RefCell::new(Core{display:Display{modes:[();3],mode:1,stack:vec![Owner{mode:1}],known:true,outstanding:0},retired:0});}
fn with_core<R>(f:impl FnOnce(&mut Core)->R)->Option<R>{Some(CORE.with(|c|f(&mut c.borrow_mut())))}
fn caller()->Result<u64,i64>{Ok(7)}fn owner(_:u64)->bool{true}
fn now_ns()->u64 { 100 }
fn read_arg<T:Plain>(arg:u64,len:u64)->Result<T,i64>{
 assert_ne!(arg,0);
 if len!=std::mem::size_of::<T>() as u64 {return Err(EINVAL);}
 Ok(unsafe{(arg as *const T).read()})
}
fn write_arg<T:Plain>(arg:u64,value:&T)->Result<(),i64>{
 assert!(!ACTIVE.load(Ordering::Acquire), "report copied under the transition");
 unsafe{(arg as *mut T).write(*value);}
 Ok(())
}
struct Transition;
impl Transition{fn for_mutation(group:u64)->Result<Self,i64>{
 assert_eq!(group,7);
 assert!(!ACTIVE.swap(true,Ordering::AcqRel));
 Ok(Self)
}}
impl Drop for Transition {fn drop(&mut self){assert!(ACTIVE.swap(false,Ordering::AcqRel));}}
mod arch {pub fn with_interrupts<R>(f:impl FnOnce()->R)->R{
 use super::{ENABLED,Ordering};
 assert!(!ENABLED.swap(true,Ordering::AcqRel));
 let result=f();
 ENABLED.store(false,Ordering::Release);
 result
}}
fn failed_mode(index:u32)->abi::ModeReport{
 abi::ModeReport::refused(index,EIO,abi::mode_phase::RASTER_LATCH,17,[3,4,5,6],"uncertain latch")
}
mod gk208 {
 pub(crate) use crate::mode_attempt::ModeAttempt;
 pub(crate) fn set_mode(index:u32)->Result<ModeAttempt, super::abi::ModeReport>{
 assert!(super::ENABLED.load(super::Ordering::Acquire));assert!(super::ACTIVE.load(super::Ordering::Acquire));
 super::with_core(|c|{assert_eq!(c.retired,0);assert_eq!(c.display.mode,1);});
 super::CALLED.store(index+1,super::Ordering::Release);
 if super::FAIL.load(super::Ordering::Acquire){Err(super::failed_mode(index))}
 else{Ok(ModeAttempt::new(index,super::abi::mode_phase::RECORD,super::now_ns(),[0;4]))}
}}
// FUNCTION
fn legacy(index:u32)->Result<u64,i64>{
 let mut a=abi::SetMode{index,..abi::SetMode::ZERO};
 set_mode(&mut a as *mut _ as u64,16)
}
fn main(){
 assert_eq!(legacy(3),Err(EINVAL));assert_eq!(CALLED.load(Ordering::Acquire),0);
 FAIL.store(true,Ordering::Release);
 assert_eq!(legacy(0),Err(EIO));
 with_core(|c|{assert_eq!(c.display.mode,1);assert_eq!(c.display.stack[0].mode,1);assert_eq!(c.retired,0);assert!(!c.display.known,"uncertain native latch left old binding known");});
 let mut report=abi::ModeReport::ZERO;
 assert_eq!(set_mode(&mut report as *mut _ as u64,256),Err(EIO));
 assert!(report==failed_mode(0),"detailed refusal lost its original phase, state or reason");
 with_core(|c|{assert_eq!(c.display.mode,1);assert_eq!(c.display.stack[0].mode,1);assert_eq!(c.retired,0);assert!(!c.display.known);});
 FAIL.store(false,Ordering::Release);assert_eq!(legacy(0),Ok(0));
 with_core(|c|{assert_eq!(c.display.mode,0);assert_eq!(c.display.stack[0].mode,0);assert_eq!(c.retired,1);assert!(c.display.known);});
}
'''.replace('// FUNCTION',function)
        run_fixture(fixture, 'hook')
if __name__=='__main__':unittest.main()
