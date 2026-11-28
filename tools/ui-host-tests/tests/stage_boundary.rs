//! Drive the production readback parser and stage boundary verdict with wire records.
#[path = "../../../libs/libbreenix/src/suite_stage/observation.rs"]
mod observation;

use gpu_abi::record;
use std::cell::RefCell;

thread_local! {
    static RECORD: RefCell<[u8; record::SIZE]> = const { RefCell::new([0; record::SIZE]) };
}

mod gpu {
    pub use gpu_abi as abi;

    pub fn current_mode() -> Result<abi::Mode, i64> {
        Ok(abi::Mode {
            width: 2,
            height: 1,
            scale: 1,
            reserved: 0,
        })
    }
}

mod window {
    pub use breengel_abi as abi;

    pub fn readback(rb: &mut abi::Readback) -> Result<(), i32> {
        assert_eq!(rb.dst_len, 8);
        assert_eq!(rb.record_len as usize, gpu_abi::record::SIZE);
        assert_ne!(rb.dst, 0);
        assert_ne!(rb.record, 0);
        // The production observation owns both buffers for the duration of readback.
        super::RECORD.with_borrow(|record| unsafe {
            std::ptr::copy_nonoverlapping(record.as_ptr(), rb.record as *mut u8, record.len());
        });
        Ok(())
    }
}

fn boundary(backend: u32, flags: u32, boundary: u32) -> Result<(), String> {
    RECORD.with_borrow_mut(|bytes| {
        *bytes = [0; record::SIZE];
        for (offset, word) in [
            (record::VERSION_OFF, 2),
            (record::SIZE_OFF, 1024),
            (record::BACKEND, backend),
            (record::BOUNDARY, boundary),
            (record::FLAGS, flags),
            (record::WIDTH, 2),
            (record::HEIGHT, 1),
            (record::PRESENT_FENCE, 9),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
        }
    });
    let mut pixels = Vec::new();
    let seen = observation::observe(&mut pixels)?;
    assert_eq!(pixels.len(), 8);
    assert_eq!((seen.width, seen.height, seen.present_fence), (2, 1, 9));
    seen.check_boundary()
}

#[test]
fn observation_requires_the_backend_and_boundary_to_agree() {
    for backend in [4, 5] {
        for flags in [1, 3] {
            assert!(boundary(backend, flags, 4).is_ok());
            assert_eq!(
                boundary(backend, flags, 5),
                Err("invalid observation boundary combination".into())
            );
        }
        assert!(boundary(backend, 2, 4).is_err());
    }
    for flags in [1, 3] {
        assert!(boundary(6, flags, 5).is_ok());
    }
    assert_eq!(
        boundary(6, 1, 4),
        Err("invalid observation boundary combination".into())
    );
    assert!(boundary(6, 2, 5).is_err());
    assert_eq!(
        boundary(7, 1, 5),
        Err("invalid observation boundary combination".into())
    );
    assert_eq!(
        boundary(6, 5, 5),
        Err("invalid observation boundary combination".into())
    );
}
