//! A0B5 packets must release completion through CE after the data transfer.
extern crate alloc;
#[path = "../kernel/src/gpu/gk208/copy.rs"] mod copy;
use copy::{encode, Rect};

fn methods(words: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let mut result=Vec::new(); let mut at=0;
    while at<words.len() {
        let h=words[at]; let count=((h>>16)&0x1fff) as usize;
        assert_eq!(h>>29,1); assert_eq!((h>>13)&7,4);
        assert!(count>0); result.push(((h&0x1fff)*4,words[at+1..at+1+count].to_vec()));
        at+=count+1;
    }
    result
}
#[test]
fn rectangles_use_virtual_addresses_and_engine_ordered_epoch_releases() {
    let r=Rect{src:0x200ffd,dst:0x400fff,width:257,height:7,src_pitch:271,dst_pitch:283};
    let packets=methods(&encode(r,0x800000,0x12345678abcdef01,77).unwrap());
    assert_eq!(packets[0],(0,vec![0xa0b5]));
    assert!(packets.contains(&(0x400,vec![0,0x200ffd,0,0x400fff,271,283,257,7])));
    let launches:Vec<_>=packets.iter().filter(|(m,_)|*m==0x300).map(|(_,v)|v[0]).collect();
    assert_eq!(launches,vec![0x386,0x0c,0x0c,0x0c]);
    let sem:Vec<_>=packets.iter().filter(|(m,_)|*m==0x240).map(|(_,v)|v.clone()).collect();
    assert_eq!(sem,vec![vec![0,0x800004,0xabcdef01],vec![0,0x800008,0x12345678],vec![0,0x800000,77]]);
}
#[test]
fn an_image_is_emptied_before_the_copy_into_it() {
    let image = |address| copy::Image { address, width: 60, height: 20, texel_bytes: 4, pitch: 256, block_height: 1, bytes: 256 * 24 };
    let (from, to) = (image(0x20_0000), image(0x40_0000));
    let plan = copy::region(from, to, [3, 4, 5, 6, 3, 4], None).unwrap();
    // The launches, each with the place, the width, and the height that it writes.
    let launches = |plan| {
        let (mut out, mut at) = (Vec::new(), [0; 3]);
        for (method, words) in methods(&copy::encode_plan(plan, 0x1_0000, 7, 19).unwrap()) {
            if method == 0x400 { at = [words[3], words[6], words[7]]; }
            if method == 0x300 { out.push((words[0], at)); }
        }
        out
    };
    let plain = launches(plan);
    let emptied = launches(plan.into_empty(to).unwrap());
    assert_eq!(emptied[0], (0x686, [0x40_0000, 60, 20]));
    assert_eq!(emptied[1..], plain);
}
#[test]
fn encoder_rejects_overflow_bad_pitches_and_unstaged_overlap() {
    let good=Rect{src:0x200000,dst:0x400000,width:4097,height:2,src_pitch:4111,dst_pitch:8192};
    for r in [Rect{width:0,..good},Rect{height:0,..good},Rect{width:9000,..good},
              Rect{src:(1<<40)-4096,..good},Rect{dst:u64::MAX,..good},
              Rect{dst:good.src+1,..good}] {
        assert!(encode(r,0x800000,1,1).is_err());
    }
    assert!(encode(good,0x800001,1,1).is_err());
    assert!(encode(good,(1<<40)-8,1,1).is_err());
    assert!(encode(good,0x800000,0,1).is_err());
}

#[test]
fn suppressed_release_executes_the_same_data_launch_without_a_semaphore() {
    let r=Rect{src:0x400000,dst:0x500000,width:8192,height:1,src_pitch:8192,dst_pitch:8192};
    let p=methods(&copy::transfer(r).unwrap());
    assert_eq!(p.len(),3);
    assert_eq!(p[2],(0x300,vec![0x386]));
    assert!(!p.iter().any(|(m,_)|*m==0x240));
    assert_eq!(p,methods(&encode(r,0x108000,42,99).unwrap())[..3]);
}

mod allocation {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
        static FAIL_AT: Cell<usize> = const { Cell::new(0) };
    }

    struct RefusingAllocator;

    fn refuse() -> bool {
        ATTEMPTS.try_with(|attempts| {
            attempts.set(attempts.get() + 1);
            FAIL_AT.with(|fail_at| fail_at.get() == attempts.get())
        }).unwrap_or(false)
    }

    unsafe impl GlobalAlloc for RefusingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if refuse() { std::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if refuse() { std::ptr::null_mut() } else { unsafe { System.realloc(ptr, layout, new_size) } }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: RefusingAllocator = RefusingAllocator;

    fn check_refusals(encode: impl Fn() -> Result<Vec<u32>, &'static str>) {
        ATTEMPTS.set(0);
        let expected = encode().unwrap();
        let count = ATTEMPTS.get();
        assert!(count > 0);
        for ordinal in 1..=count {
            ATTEMPTS.set(0);
            FAIL_AT.set(ordinal);
            let result = encode();
            FAIL_AT.set(0);
            assert_eq!(result, Err("CE command allocation failed"));
            assert_eq!(encode().unwrap(), expected);
        }
    }

    #[test]
    fn command_refusal_does_not_publish_partial_copy_or_zero() {
        let rect = Rect {
            src: 0x400000, dst: 0x500000, width: 8192, height: 1,
            src_pitch: 8192, dst_pitch: 8192,
        };
        let image = copy::Image {
            address: 0x200000, width: 32, height: 16, texel_bytes: 4,
            pitch: 128, block_height: 1, bytes: 2048,
        };
        check_refusals(|| encode(rect, 0x10000, 7, 19));
        check_refusals(|| copy::encode_plan(copy::zero(image).unwrap(), 0x10000, 7, 19));
    }
}
