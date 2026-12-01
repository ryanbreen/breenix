extern crate alloc;
#[path = "../kernel/src/gpu/completion.rs"] pub mod gpu_completion;
#[path = "../libs/libbreenix/src/crypto/sha256.rs"] pub mod sha256;
pub mod block { pub mod install { pub mod sha256 { pub use crate::sha256::*; } } }
macro_rules! serial_println { ($($arg:tt)*) => { println!($($arg)*) }; }
pub(crate) use serial_println;
pub mod timer {
    use core::sync::atomic::{AtomicU64, Ordering};
    static TSC: AtomicU64 = AtomicU64::new(300_000_000_000);
    pub fn rdtsc() -> u64 { TSC.fetch_add(30_000, Ordering::Relaxed) }
    pub fn frequency_hz() -> u64 { 3_000_000_000 }
}
pub mod gpu {
    pub mod dma { pub struct Pages; }
    use gpu_abi::{self as abi, capability, test_point, Plain};
    use dev::Device;
    // Only the surrounding core storage and engine are fixtures. The gate and
    // early-probe entry point are extracted from gpu/mod.rs by the host runner.
    struct Core { resetting: bool, status: u32, caps: abi::Caps,
        have: [bool; capability::LAST as usize + 1] }
    impl Core {
        fn empty() -> Self { Self { resetting: false, status: abi::status::NO_DEVICE,
            caps: abi::Caps::ZERO, have: [false; capability::LAST as usize + 1] } }
        // SHARED_CORE_ADMISSION
    }
    // PROBE_ADMISSION
    std::thread_local! { pub static IGNORE_MASK: core::cell::Cell<bool> = const { core::cell::Cell::new(false) }; }

    #[test] fn shared_admission_keeps_virtual_mask_and_missing_device_rules() {
        let mut core = Core::empty();
        assert_eq!(core.admission_on(None, |_, _| panic!("absent device consumed mask")),
            Err((abi::status::NO_DEVICE, 0)));
        core.have.fill(true);
        let device = Device::Other;
        assert_eq!(core.admission_on(Some(&device), |point, target| {
            assert_eq!((point, target), (test_point::MASK_CAPABILITY, 0));
            Some(u64::from(capability::FEATURE_3D))
        }), Err((abi::status::MISSING_CAPABILITY, capability::FEATURE_3D)));
        assert_eq!(core.admission_on(Some(&device), |_, _| None), Ok(()));
    }
    #[test] fn detached_native_recovery_uses_the_measured_admission_snapshot() {
        let mut core = Core::empty();
        core.resetting = true;
        core.status = abi::status::ADMITTED;
        core.caps.backend = abi::backend::GK208;
        core.caps.status = abi::status::ADMITTED;
        assert_eq!(core.admission_on(None, |_, _| None), Ok(()),
            "a worker detaching an admitted device must not expose empty virtual capability bits");
        assert_eq!(core.admission_on(None, |_, _| Some(u64::from(capability::FEATURE_3D))),
            Err((abi::status::MISSING_CAPABILITY, capability::FEATURE_3D)));
        core.resetting = false;
        assert_eq!(core.admission_on(None, |_, _| panic!("failed device consumed mask")),
            Err((abi::status::DEVICE_FAILED, 0)));
    }
    pub fn record_native_refusal(caps: gpu_abi::Caps) {
        assert_eq!(caps.backend, gpu_abi::backend::GK208);
        assert_eq!(caps.status, gpu_abi::status::MISSING_CAPABILITY);
        assert_eq!(caps.capability_origin(caps.missing), 0);
    }
    pub mod dev {
        #[derive(Clone, Copy)] pub enum Tag { Sync(u64) }
        pub struct Done {pub tag:Tag,pub fence:Option<u64>,pub native_fence:Option<u64>,pub answer:u32,pub echoed:u64,pub fenced:bool}
        impl Done {pub fn matches_fence(&self,f:u64)->bool {crate::gpu_completion::matches_echo(self.fence,self.native_fence,self.echoed,self.fenced,f)}}
        pub enum Reap {Empty,Accepted(Tag),Done(Done),Fault,Reset(Tag)}
        pub enum Request {Gk208(crate::gk208::adapter::Request),Other}
        pub enum Device {Gk208(crate::gk208::adapter::Device),Other}
        impl Device {
            pub fn send(&mut self,r:Request)->Result<(),Request>{match (self,r) {(Self::Gk208(d),Request::Gk208(r))=>d.send(r).map_err(Request::Gk208),(_,r)=>Err(r)}}
            pub fn reap(&mut self)->Reap{match self {Self::Gk208(d)=>d.reap(),_=>Reap::Empty}}
            pub fn outstanding(&self)->usize{match self {Self::Gk208(d)=>d.outstanding(),_=>0}}
            pub fn needs_reset(&self)->bool{match self {Self::Gk208(d)=>d.needs_reset(),_=>true}}
        }
    }
}
pub mod gk208 {
    #[path = "../../kernel/src/gpu/gk208/present.rs"] pub mod present;
    #[path = "../../kernel/src/gpu/gk208/queue.rs"] pub mod queue;
    #[path = "../../kernel/src/gpu/gk208/core_record.rs"] pub mod core_record;
    #[path = "../../kernel/src/gpu/gk208/copy.rs"] pub mod copy;
    #[path = "../../kernel/src/gpu/gk208/caps.rs"] pub mod caps;
    #[allow(dead_code)] // Producer harness omits the storage/VM acknowledgement path.
    #[path = "../../kernel/src/gpu/gk208/adapter.rs"] pub mod adapter;
    pub mod channel {pub fn elapsed(begin:u64)->u64 {crate::timer::rdtsc().wrapping_sub(begin)/(crate::timer::frequency_hz()/1_000_000)}}
    pub mod bulk {pub fn line_text(s:&str)->Result<(),&'static str>{println!("{s}");Ok(())}}
    pub mod gr {
        #[path = "../../kernel/src/gpu/gk208/gr/error.rs"] pub mod error;
        pub mod draw {#[derive(Clone,Copy)] pub struct Draw {pub target_va:u64}}
        pub mod channel {
            use crate::{gpu_completion::CeSample,gk208::{adapter::Operation,core_record::Control}};
            pub struct NativeChannel {pub sample:CeSample,pub drain:u32,pub ignore_control:bool,pub published:usize,pub final_sample:Option<CeSample>,pub polls:usize}
            impl NativeChannel {
                pub fn identity(&self)->(u64,u64){(0x123000,17)}
                pub fn error_trap(&self)->Result<Option<super::error::Trap>, &'static str>{Ok(None)}
                pub fn acknowledge_error(&mut self,_:super::error::Trap,_:u32)->Result<(), &'static str>{panic!("producer does not inject PGRAPH traps")}
                pub fn healthy(&self)->Result<(), &'static str>{Ok(())}
                pub fn wait_pri(&self) -> Result<(), &'static str> {
                    panic!("core producer fixture does not inject pending PRI errors")
                }
                pub fn published(&self,sequence:u32)->bool{self.sample.consumed==sequence}
                pub fn publish(&mut self,sequence:u32,_:&Operation)->Result<(),&'static str>{self.published+=1;self.final_sample=None;self.polls=0;self.sample=CeSample{context:0x123000,epoch:17,sequence,consumed:sequence,healthy:true};self.drain=0;Ok(())}
                pub fn present(&mut self,_:crate::gk208::present::Surface,_:bool)->Result<(),&'static str>{
                    panic!("core producer does not bind a scanout")
                }
                pub fn present_complete(&mut self, _: crate::gk208::present::Surface) -> Result<bool, &'static str> {
                    panic!("core producer does not bind a scanout")
                }
                pub fn publish_draw(&mut self,_:u32,_:&crate::gk208::adapter::EncodedDraw)->Result<(),&'static str>{
                    panic!("core producer fixture does not issue encoded BGL draws")
                }
                pub fn publish_probe(&mut self,sequence:u32,op:&Operation,control:Control)->Result<(),&'static str>{
                    self.publish(sequence,op)?;
                    if self.ignore_control{return Ok(());}
                    let Operation::Copy(rect)=*op else {panic!("control must be a copy")};
                    let words=crate::gk208::copy::probe_encode(rect,0x2000000,17,sequence,control)?;
                    let mut receipt=[0u32;4];let mut pending=(0,0);let mut offset=0;
                    while offset<words.len(){let header=words[offset];let count=((header>>16)&0x1fff) as usize;let method=(header&0x1fff)*4;
                        if method==0x240 {assert_eq!(count,3);pending=(words[offset+2],words[offset+3]);}
                        if method==0x300 && words[offset+1]==0xc {let slot=((pending.0-0x2000000)/4) as usize;receipt[slot]=pending.1;}
                        offset+=count+1;
                    }
                    self.sample.sequence=receipt[0];self.sample.epoch=u64::from(receipt[1])|(u64::from(receipt[2])<<32);self.drain=receipt[3];
                    // Model a sample racing epoch writes before the terminal word.
                    self.final_sample=Some(self.sample);self.sample.epoch=0;Ok(())
                }
                pub fn sample(&mut self,_:u32)->Result<CeSample,&'static str>{
                    self.polls+=1;
                    // A consumed stream can precede the engine release.
                    if self.drain==0 && self.polls<=3 {Ok(CeSample{sequence:0,..self.sample})} else {Ok(self.sample)}
                }
                pub fn sample_wait(&mut self, sequence: u32) -> Result<CeSample, &'static str> {
                    self.sample(sequence)
                }
                pub fn transfer_drain(&mut self,sequence:u32)->Result<CeSample,&'static str>{
                    let mut sample=self.sample(sequence)?;sample.sequence=self.drain;Ok(sample)
                }
                pub fn probe_drained(&mut self,sequence:u32)->Result<bool,&'static str>{if self.drain==sequence {if let Some(s)=self.final_sample.take(){self.sample=s;}Ok(true)} else {Ok(false)}}
                pub fn reset(&mut self)->Result<(),&'static str>{Ok(())}
                pub fn restart(&mut self)->Result<(),&'static str>{Ok(())}
            }
        }
    }
    pub mod native {
        use alloc::string::String;
        pub mod timer {pub use crate::timer::*;}
        // PRODUCER
        pub(super) fn exercise_mask() -> (Result<(), &'static str>, String, usize) {
            use crate::{gpu::dev::Device, gpu_completion::CeSample};
            use super::{adapter, gr::channel::NativeChannel, copy::Rect, core_record::Control};
            let channel = NativeChannel { sample: CeSample { context: 0x123000, epoch: 17,
                sequence: 0, consumed: 0, healthy: true }, drain: 0, ignore_control: false,
                published: 0, final_sample: None, polls: 0 };
            let mut board = super::caps::BoardState::empty();
            board.chipset = 0x106; board.channel = (0x123000, 17);
            board.graphics_ready = true; board.created_classes = gpu_abi::gk208::CAPSET_IDS;
            let mut device = Device::Gk208(adapter::Device::probe(channel, board, 5));
            let mut producer = CoreProducer::new();
            let result = producer.one(&mut device, adapter::Operation::Copy(Rect { src: 0x400000,
                dst: 0x456000, width: 256, height: 64, src_pitch: 256, dst_pitch: 256 }),
                "copy", Control::MaskedClass);
            let Device::Gk208(device) = device else { unreachable!() };
            (result.map(|_| ()), producer.rows, device.into_probe_channel().published)
        }
        pub(super) fn exercise(ignore:bool)->(Result<(),&'static str>,String,usize) {
            use crate::{gpu::dev::Device,gpu_completion::CeSample};
            use super::{adapter,gr::{channel::NativeChannel,draw::Draw},copy::Rect};
            let channel=NativeChannel{sample:CeSample{context:0x123000,epoch:17,sequence:0,consumed:0,healthy:true},drain:0,ignore_control:ignore,published:0,final_sample:None,polls:0};
            let mut board=super::caps::BoardState::empty();board.chipset=0x106;board.channel=(0x123000,17);board.graphics_ready=true;board.created_classes=gpu_abi::gk208::CAPSET_IDS;
            let mut d=Device::Gk208(adapter::Device::probe(channel,board,5));let mut p=CoreProducer::new();
            let result=(||{let receipt=p.run(&mut d,adapter::Operation::Draw(Draw{target_va:0x456000}),"triangle")?;
                assert_eq!((receipt.request.sequence,receipt.sample.sequence),(6,6));assert!((1..1_000).contains(&receipt.elapsed_us),"clean completion duration must be microseconds");
                p.run(&mut d,adapter::Operation::Copy(Rect{src:0x400000,dst:0x456000,width:256,height:64,src_pitch:256,dst_pitch:256}),"copy")?;Ok(())})();
            p.emit().unwrap();let Device::Gk208(d)=d else{unreachable!()};
            (result,p.rows,d.into_probe_channel().published)
        }
    }
    #[test] fn mask_ignoring_admission_cannot_satisfy_the_control() {
        crate::gpu::IGNORE_MASK.with(|v| v.set(true));
        let (result, rows, count) = native::exercise_mask();
        crate::gpu::IGNORE_MASK.with(|v| v.set(false));
        assert!(result.is_err(), "a mask-ignoring admission falsely satisfied the control: {rows}");
        assert!(rows.contains("\"outcome\":\"error\""));
        assert_eq!(count, 0, "ordinary missing format admission must not publish");
    }
    #[test] fn clean_requests_follow_three_real_adapter_controls() {
        let (result,rows,count)=native::exercise(false);assert!(result.is_ok());
        assert_eq!(rows.matches("\"type\":\"caps\"").count(),1);
        assert_eq!(rows.matches("\"type\":\"completion\"").count(),8);
        assert_eq!(count,7,"the masked request must not publish");
        for control in ["withheld-release","stale-epoch","masked-class"] {assert_eq!(rows.matches(&format!("\"control\":\"{control}\"")).count(),1);}
        let controls:Vec<_>=rows.lines().filter(|r|r.contains("\"control\"")).collect();
        for i in [1,3,5] {assert!(!controls[i].contains("\"outcome\":\"done\""));assert!(controls[i+1].contains("\"outcome\":\"done\""));}
    }
    #[test] fn a_control_that_really_completes_is_recorded_as_a_failure() {
        let (result,rows,count)=native::exercise(true);assert!(result.is_err());assert_eq!(count,2);
        let last=rows.lines().last().unwrap();assert!(last.contains("\"outcome\":\"error\""));assert!(last.contains(&format!("\"answer\":{}",gpu_abi::gk208::SUCCESS)));
        assert!(!rows.contains("after-withheld"));
    }
}
