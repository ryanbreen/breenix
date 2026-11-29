mod common;
#[path = "../../test-support/fail_alloc.rs"]
mod fail_alloc;

use block_host_tests::block::BlockError;
use block_host_tests::cache::{BufferCache, WriteGroup};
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
        if result == Err(BlockError::IoError) {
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
fn refused_submit_workspace_sends_no_run_and_releases_dirty_bytes() {
    let mut failures = 0;
    for nth in 0.. {
        let device = CountingDevice::new(8);
        let cache = BufferCache::new(YieldWait::default());
        let group = WriteGroup::hold(&device, Arc::new(|| {}));
        for block in [1, 2, 5] {
            cache
                .write(&device, group.clone(), block, &pattern(block))
                .unwrap();
        }
        let (result, failed) = fail_alloc::fail_nth(nth, || cache.submit(&device, &group).wait());
        if !failed {
            assert_eq!(result, Ok(()));
            assert_eq!(
                device.take_calls(),
                [
                    Call::Write { start: 1, count: 2 },
                    Call::Write { start: 5, count: 1 },
                ]
            );
            break;
        }
        failures += 1;
        assert_eq!(result, Err(BlockError::IoError));
        assert!(device.take_calls().is_empty());
        assert_eq!(cache.resident_bytes(), 0);
        for block in [1, 2, 5] {
            assert_eq!(device.media(block), [0; SIZE]);
            assert_eq!(cache.status(&device, block), None);
        }
        // The request may be staged and submitted again after the refusal.
        cache.write(&device, group.clone(), 1, &pattern(1)).unwrap();
        assert_eq!(cache.submit(&device, &group).wait(), Ok(()));
        assert_eq!(device.media(1), pattern(1));
    }
    assert_eq!(failures, 2);
}
