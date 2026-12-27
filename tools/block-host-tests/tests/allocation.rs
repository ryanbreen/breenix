mod common;
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

use block_host_tests::block::BlockError;
use block_host_tests::cache::{BufferCache, BufferStatus, WriteGroup};
use common::{pattern, Call, CountingDevice, YieldWait, SIZE};
use std::sync::Arc;

#[test]
fn read_refusal_precedes_io_and_optional_copies_cannot_fail_the_read() {
    let mut admission_refusals = 0;
    let mut copy_refusals = 0;
    for nth in 0.. {
        let device = CountingDevice::patterned(8);
        let cache = BufferCache::new(YieldWait::default());
        let mut bytes = [0; 2 * SIZE];
        let (result, failed) =
            fail_alloc::fail_nth(nth, || cache.read_blocks(&device, 2, 2, &mut bytes));
        // A refused admission is OutOfMemory, not a device failure (E1-15b, 7eeb1ebdb).
        if result == Err(BlockError::OutOfMemory) {
            assert!(failed);
            assert!(device.take_calls().is_empty());
            assert_eq!(bytes, [0; 2 * SIZE]);
            admission_refusals += 1;
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(device.take_calls(), [Call::Read { start: 2, count: 2 }]);
            assert_eq!(bytes[..SIZE], pattern(2));
            assert_eq!(bytes[SIZE..], pattern(3));
            copy_refusals += usize::from(failed);
        }
        for (i, block) in [2, 3].into_iter().enumerate() {
            if let Some(buffer) = cache.pin(&device, block) {
                assert_eq!(&**buffer, &bytes[i * SIZE..][..SIZE]);
            } else {
                assert_eq!(cache.status(&device, block), None);
            }
        }
        if !failed {
            break;
        }
    }
    assert_eq!(admission_refusals, 1);
    assert!(copy_refusals > 0);
}

/// swapd reads a block of pointers with no memory left, and that read has to
/// succeed: the copy for the next reader is all that needs memory (#4552).
#[test]
fn a_block_read_needs_memory_only_for_its_copy() {
    for nth in 0.. {
        let device = CountingDevice::patterned(8);
        let cache = BufferCache::new(YieldWait::default());
        // The admission's own record is made here, once for a device.
        cache.read(&device, 7, &mut [0; SIZE]).unwrap();
        let mut bytes = [0; SIZE];
        let (result, failed) = fail_alloc::fail_nth(nth, || cache.read(&device, 2, &mut bytes));
        assert_eq!((result, bytes), (Ok(()), pattern(2)), "allocation {nth}");
        cache.read(&device, 2, &mut bytes).unwrap();
        assert_eq!(bytes, pattern(2));
        if !failed {
            break;
        }
    }
}

#[test]
fn refused_group_creation_cannot_submit_io() {
    let device = Arc::new(CountingDevice::new(8));
    let cache = BufferCache::new(YieldWait::default());
    for nth in 0.. {
        let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let (group, failed) =
            fail_alloc::fail_nth(nth, || WriteGroup::ready_hold(device.clone(), callback));
        if !failed {
            assert!(matches!(group, WriteGroup::Hold(_)));
            break;
        }
        assert_eq!(
            cache.write(device.as_ref(), group.clone(), 2, &pattern(2)),
            Err(BlockError::IoError)
        );
        assert_eq!(
            cache.submit(device.as_ref(), &group).wait(),
            Err(BlockError::IoError)
        );
        assert!(device.take_calls().is_empty());
    }
}

#[test]
fn refused_submit_workspace_drains_staged_blocks_without_coalescing() {
    // Refuse the snapshot list, then the scratch buffer, and compare with
    // coalescing when both reservations succeed. Also exercise a device error
    // during fallback and check that the later block still reaches the device.
    for (nth, bad_block) in [(0, None), (1, None), (2, None), (1, Some(2))] {
        let device = CountingDevice::new(8);
        let cache = BufferCache::new(YieldWait::default());
        let group = WriteGroup::hold(&device, Arc::new(|| {}));
        let blocks = [1, 2, 5];
        for block in blocks {
            cache
                .write(&device, group.clone(), block, &pattern(block))
                .unwrap();
        }
        device.fail_on(bad_block);
        let (result, failed) = fail_alloc::fail_nth(nth, || cache.submit(&device, &group).wait());
        assert_eq!(failed, nth < 2);
        assert_eq!(
            result,
            bad_block.map_or(Ok(()), |_| Err(BlockError::IoError)),
            "allocation {nth}, device error at {bad_block:?}"
        );
        if failed {
            assert_eq!(
                device.take_calls(),
                blocks.map(|start| Call::Write { start, count: 1 })
            );
            assert_eq!(cache.resident_bytes(), 0);
        } else {
            assert_eq!(
                device.take_calls(),
                [
                    Call::Write { start: 1, count: 2 },
                    Call::Write { start: 5, count: 1 },
                ]
            );
        }
        for block in blocks {
            if Some(block) == bad_block {
                assert_eq!(device.media(block), [0; SIZE]);
                assert_eq!(cache.status(&device, block), Some(BufferStatus::Failed));
            } else {
                assert_eq!(device.media(block), pattern(block));
                let status = if failed {
                    None
                } else {
                    Some(BufferStatus::Clean)
                };
                assert_eq!(cache.status(&device, block), status);
            }
        }
    }
}
