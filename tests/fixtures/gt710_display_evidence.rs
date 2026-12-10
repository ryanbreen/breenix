#![allow(dead_code)] // Real present.rs also includes command encoders outside this fixture.
extern crate alloc;
extern crate self as spin;
use std::collections::BTreeMap;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {pub const fn new(v:T)->Self{Self(std::sync::Mutex::new(v))}pub fn lock(&self)->std::sync::MutexGuard<'_,T>{self.0.lock().unwrap()}}
struct Registers(BTreeMap<usize,u32>);
impl Registers {fn read(&self,r:usize)->u32{self.0[&r]}}
#[path="@ROOT@/kernel/src/gpu/gk208/present.rs"] mod present;
#[path="@ROOT@/kernel/src/gpu/gk208/display_evidence.rs"] mod display_evidence;
#[path="@ROOT@/kernel/src/gpu/gk208/history.rs"] mod history;
mod block {pub mod install {#[path="@ROOT@/libs/libbreenix/src/crypto/sha256.rs"] pub mod sha256;}}
mod gpu {
 pub fn display_active()->bool{true}
 pub mod console {pub fn active()->bool{true}}
 #[path="@ROOT@/kernel/src/gpu/text.rs"] pub(crate) mod text;
}
mod signal {
 static NS:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
 pub fn monotonic_nanos()->u64 { NS.fetch_add(16_661_000,std::sync::atomic::Ordering::SeqCst) }
}
mod firmware_writes {pub fn count()->u64{51}}
fn hex(b:&[u8])->String{b.iter().map(|v|format!("{v:02x}")).collect()}
struct Allocation {start:u64,size:u64}
struct Resources;
impl Resources {
 fn hold(&mut self,r:u32)->Result<u32,&'static str>{Ok(r)}
 fn scanout_allocation(&self,_:u32)->Option<Allocation>{Some(Allocation{start:0x30000000,size:16384000})}
}
struct Evo {head:u32}
struct Console {vram:u64,bytes:usize}
struct Session {resources:Resources,evo:Evo,console:Console,scanout:Vec<u32>,mode:u32,pending_present:Option<present::Surface>,ready_present:Option<present::Receipt>}
static SESSION:Mutex<Option<Session>>=Mutex::new(None);
mod native {
 pub static RETAINED:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
 pub fn present_accepted(_: &mut super::Evo,_:&mut super::Registers,_:super::present::Surface,_:u32)
 ->Result<Option<super::present::Receipt>,&'static str>{
  Ok(RETAINED.load(std::sync::atomic::Ordering::SeqCst).then_some(super::present::Receipt{notifier:0xcafe0001,active:[7;5],armed:[7;5]}))
 }
 pub fn restore_accepted(_: &mut super::Evo,_:&mut super::Registers,surface:super::present::Surface,mode:u32)
 ->Result<Option<super::present::Receipt>,&'static str>{
  assert_eq!((surface.width,surface.height,mode),(1024,768,0));
  Ok(Some(super::present::Receipt{notifier:0xcafe0003,active:[9;5],armed:[9;5]}))
 }
 pub fn wait_present(e: &mut super::Evo,r:&mut super::Registers,s:super::present::Surface,mode:u32)
 ->Result<super::present::Receipt,&'static str>{present_latched(e,r,s,mode).map(|v|v.unwrap())}
 pub fn present_latched(_: &mut super::Evo,_:&mut super::Registers,_:super::present::Surface,_:u32)
 ->Result<Option<super::present::Receipt>,&'static str>{
  assert!(!RETAINED.load(std::sync::atomic::Ordering::SeqCst),"retained refresh polled an old flip notifier");
  Ok(Some(super::present::Receipt{notifier:1,active:[0;5],armed:[0;5]}))
 }
}
// PROCESS_PRESENT
#[test] fn retain_latest_two_modes_and_export_raw_registers_with_matching_digests(){
 display_evidence::baseline(50);
 let mut regs=Registers(BTreeMap::new());
 for bank in [0x640000,0x660000]{for m in [0x42c,0x494,0x4b0,0x4b8,0x4bc,0x4c0,0x4c4,0x4c8]{regs.0.insert(bank+m,m as u32);}}
 regs.0.insert(0x64041c,123);regs.0.insert(0x640420,456);
 for n in 0..500 {
  let (w,h)=if n%2==0{(1024,768)}else{(1280,1024)};
  let surface=present::Surface{resource:n+1,address:0x1000000,width:w,height:h,pitch:w*4,block_height:0,format:0,dma:1};
  // Keep the latch distinct from the requested surface in this transport
  // check: the observer must report the raw receipt, not reconstruct it.
  let receipt=present::Receipt{notifier:1,active:[0x20000,2,3,4,5],armed:[0x20000,2,3,4,5]};
  display_evidence::record(&mut regs,0,surface,&receipt,n%2);
 }
 display_evidence::sample(0,64,0x12345678,0xdeadbeef);
 display_evidence::sample(0,128,0,0); // Preserve the first mismatch.
 display_evidence::sample(1,256,0xaabbccdd,0x11223344);
 let exported=display_evidence::export().unwrap();assert_eq!(exported.len(),4);
 assert!(exported[2].0.contains("\"stage\":0,\"offset\":64,\"expected\":305419896,\"actual\":3735928559"));
 assert!(exported[3].0.contains("\"stage\":1,\"offset\":256,\"expected\":2864434397,\"actual\":287454020"));
 for ((text,anchor),seq) in exported.iter().zip([499,500]) {
  assert!(text.contains(&format!("\"sequence\":{seq}")));
  assert!(text.contains(&format!("\"mode\":{}",seq-499)));
  assert!(text.contains("\"requested\":16777216"));assert!(text.contains("\"active\":[131072, 2, 3, 4, 5]"));
  assert!(text.contains("\"viewport_active\":[1068, 1172, 1200, 1208, 1212, 1216, 1220, 1224]"));
  assert!(text.contains("\"raster\":[123, 456]"));assert!(text.contains("\"firmware_writes\":1"));
  assert_eq!(anchor,&format!("GT710_DISPLAY_BULK sequence={seq} bytes={} sha256={}",text.len(),hex(&block::install::sha256::sha256(text.as_bytes()))));
 }
 display_evidence::sample(0,999,0,0);display_evidence::sample(1,999,0,0);
 assert!(display_evidence::export().unwrap().is_empty(),"sample repeated in the final upload slot");
 let surface=present::Surface{resource:u32::MAX,address:0x30000000,width:1280,height:1024,pitch:5120,block_height:0,format:0,dma:1};
 let receipt=present::Receipt{notifier:1,active:[0x300000,2,3,4,5],armed:[0x400000,2,3,4,5]};
 for event in ["handoff","mode","flip","receipt"] {
  assert!(display_evidence::transition(&mut regs,0,surface,&receipt,[0x30000000,16384000],[0x30000000,16384000],event,1).is_ok());
 }
 let events=display_evidence::export_transitions().unwrap();assert_eq!(events.len(),4);
 for ((text,anchor),event) in events.iter().zip(["handoff","mode","flip","receipt"]) {
  assert!(text.starts_with("GT710_CONSOLE_V1 "));
  assert!(text.contains("\"mode\":1"));
  assert!(text.contains(&format!("\"event\":\"{event}\"")));
  // G2: the sample time belongs to this completed update, not upload time.
  let index=["handoff","mode","flip","receipt"].iter().position(|e| *e==event).unwrap();
  assert!(text.contains(&format!("\"completed_ns\":{}",(500+index)*16_661_000)),
          "completion time missing or sampled at export: {text}");
  assert!(text.contains("\"allocation\":[805306368, 16384000]"));
  assert!(text.contains("\"console\":[805306368, 16384000]"));
  assert!(text.contains("\"active\":[3145728, 2, 3, 4, 5]"));
  assert!(text.contains("\"armed\":[4194304, 2, 3, 4, 5]"));
  assert!(anchor.ends_with(&format!("bytes={} sha256={}",text.len(),hex(&block::install::sha256::sha256(text.as_bytes())))));
 }
 // Coordinator C1: 4097/4097 presents succeed without an observer drain.
 *SESSION.lock()=Some(Session{resources:Resources,evo:Evo{head:0},
  console:Console{vram:0x30000000,bytes:16384000},scanout:vec![],mode:0,pending_present:None,ready_present:None});
 for _ in 0..4097 {
  process_present(surface,false,&mut regs).unwrap();
  assert!(process_present_complete(surface,&mut regs).unwrap());
 }
 assert_eq!(SESSION.lock().as_ref().unwrap().mode,0,"present changed the owner's chosen mode");
 let small=present::Surface{width:1024,height:768,pitch:4096,..surface};
 process_present(small,false,&mut regs).unwrap();
 assert!(process_present_complete(small,&mut regs).unwrap());
 assert_eq!(SESSION.lock().as_ref().unwrap().mode,0);
 let ring=display_evidence::export_transitions().unwrap();assert_eq!(ring.len(),2048);
 assert!(ring[0].0.contains("\"sequence\":2555"));
 assert!(ring[2047].0.contains("\"sequence\":4602"));
 assert!(ring[2047].0.contains("\"dropped\":2050"));
 assert!(ring[2047].0.contains("\"mode\":0"));
 assert!(display_evidence::export_transitions().unwrap().is_empty());
 native::RETAINED.store(true,std::sync::atomic::Ordering::SeqCst);
 process_present(surface,false,&mut regs).unwrap();
 assert!(process_present_complete(surface,&mut regs).unwrap());
 assert_eq!(SESSION.lock().as_ref().unwrap().scanout.len(),1);
 assert!(SESSION.lock().as_ref().unwrap().pending_present.is_none());
 let refreshed=display_evidence::export_transitions().unwrap();
 assert_eq!(refreshed.len(),1);
 assert!(refreshed[0].0.contains("\"notifier\":3405643777"));
 process_present(small,true,&mut regs).unwrap();
 assert!(process_present_complete(small,&mut regs).unwrap());
 assert_eq!(SESSION.lock().as_ref().unwrap().mode,0);
 let restored=display_evidence::export_transitions().unwrap();
 assert_eq!(restored.len(),1);
 assert!(restored[0].0.contains("\"notifier\":3405643779"));
}
