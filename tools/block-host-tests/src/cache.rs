use crate::block::{BlockDevice, BlockError};
use crate::buffer_cache::{BufferCache, BufferStatus, WriteGroup, BUFFER_OVERHEAD};

const CHARGED_SIZE: usize = SIZE + BUFFER_OVERHEAD;
use crate::recording::{Event, HostWait, Op, RecordingDevice, SIZE};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .unwrap()
}

/// A loop device's identity ends with its attachment (`block::loops`), so the
/// cache gives back what it kept for it: clean and failed blocks, and the
/// device's admission queue.
#[test]
fn a_forgotten_device_leaves_nothing_in_the_cache() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    device.fail_write(Some(1));
    for block in [1, 3] {
        cache.write(&*device, group.clone(), block, &[9; SIZE]).unwrap();
    }
    assert_eq!(cache.submit(&*device, &group).wait(), Err(BlockError::IoError));
    assert_eq!(cache.status(&*device, 1), Some(BufferStatus::Failed));
    assert_eq!(cache.admission_queues(), 1);

    cache.discard_clean(&*device);
    assert_eq!(cache.status(&*device, 3), None);
    assert_eq!(cache.status(&*device, 1), Some(BufferStatus::Failed), "a device still in use keeps its errors");

    cache.forget_device(device.identity());
    assert_eq!(cache.status(&*device, 1), None);
    assert_eq!(cache.admission_queues(), 0);
}

/// A block that a transaction still holds stays, and its queue with it.
#[test]
fn a_forgotten_device_keeps_a_block_in_use() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    cache.write(&*device, group.clone(), 1, &[9; SIZE]).unwrap();
    cache.forget_device(device.identity());
    assert_eq!((cache.status(&*device, 1), cache.admission_queues()), (Some(BufferStatus::Dirty), 1));
    cache.submit(&*device, &group).wait().unwrap();
}

/// A commit that fails before it submits its group leaves the group's blocks
/// with no one to submit them.
#[test]
fn a_forgotten_device_gives_back_what_a_failed_commit_staged() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    for block in [1, 5, 3] {
        cache.write(&*device, group.clone(), block, &[9; SIZE]).unwrap();
    }
    drop(group);
    cache.forget_device(device.identity());
    assert_eq!((cache.status(&*device, 1), cache.status(&*device, 5), cache.admission_queues()), (None, None, 0));
    let next = WriteGroup::hold(&*device, Arc::new(|| {}));
    cache.write(&*device, next.clone(), 1, &[8; SIZE]).unwrap();
    cache.submit(&*device, &next).wait().unwrap();
}

/// Readers that wait for the device do not keep a failed commit's blocks, not
/// even as many of them as a hold of the state lock looks at. They read what
/// the device has.
#[test]
fn queued_readers_do_not_keep_what_a_failed_commit_staged() {
    const LAST: u64 = 130;
    let device = Arc::new(RecordingDevice::with_blocks(LAST + 1));
    let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    for block in 2..=LAST {
        cache.write(&*device, group.clone(), block, &[9; SIZE]).unwrap();
    }
    drop(group);
    device.hold(true, false);
    let writer = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("writer", move || c.write(&*d, WriteGroup::WriteThrough, 1, &[1; SIZE]).unwrap())
    };
    device.until(|e| e.contains(&Event::Issue(Op::Write(1))));
    // The blocks staged last are the first on the group's chain.
    let readers: Vec<_> = (LAST - 63..=LAST).map(|block| {
        let (c, d) = (cache.clone(), device.clone());
        spawn("reader", move || {
            let mut bytes = [7; SIZE];
            c.read(&*d, block, &mut bytes).unwrap();
            assert!(bytes == [0; SIZE], "block {block} was not written");
        })
    }).collect();
    device.until(|e| e.iter().filter(|e| **e == Event::Waiting("reader".into())).count() >= 64);
    cache.discard_abandoned(device.identity());
    let left = (2..=LAST).filter(|block| cache.status(&*device, *block).is_some()).count();
    device.hold(false, false);
    writer.join().unwrap();
    let read: Vec<_> = readers.into_iter().map(JoinHandle::join).collect();
    assert_eq!(left, 0, "staged blocks that no one can submit");
    assert!(read.iter().all(Result::is_ok));
    cache.discard_clean(&*device);
    assert_eq!(cache.resident_bytes(), 0);
}

/// No walk of the cache masks interrupts for a time that grows with it, and
/// the parts of a walk still do the whole work (#3014).
#[test]
fn a_walk_of_a_large_cache_lets_interrupts_in() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const BLOCKS: u64 = 2048;
    let device = Arc::new(RecordingDevice::with_blocks(BLOCKS));
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 << 20);
    let asked = Arc::new(AtomicUsize::new(0));
    let group = || {
        let asked = asked.clone();
        WriteGroup::hold(&*device, Arc::new(move || { asked.fetch_add(1, Ordering::Relaxed); }))
    };
    let sections = |work: &dyn Fn()| {
        let before = crate::masked_sections();
        work();
        crate::masked_sections() - before
    };
    let status = |block| cache.status(&*device, block);
    // Every third block is clean, or of one group or of the other.
    let (abandoned, kept) = (group(), group());
    for block in 0..BLOCKS {
        match block % 3 {
            0 => cache.read(&*device, block, &mut [0; SIZE]).unwrap(),
            1 => cache.write(&*device, abandoned.clone(), block, &[1; SIZE]).unwrap(),
            _ => cache.write(&*device, kept.clone(), block, &[2; SIZE]).unwrap(),
        }
    }
    drop(abandoned);
    assert!(sections(&|| assert_eq!(cache.release_clean().kept as u64, BLOCKS - BLOCKS.div_ceil(3))) > 8);
    assert_eq!(asked.load(Ordering::Relaxed), 2, "both groups are asked for a commit");
    assert!(sections(&|| cache.discard_abandoned(device.identity())) > 16);
    assert!((0..BLOCKS).all(|block| status(block) == (block % 3 == 2).then_some(BufferStatus::Dirty)));
    cache.submit(&*device, &kept).wait().unwrap();
    assert!((0..BLOCKS).all(|block| status(block) == (block % 3 == 2).then_some(BufferStatus::Clean)));
    assert!(sections(&|| cache.discard_clean(&*device)) > 8);
    assert_eq!(cache.resident_bytes(), 0);
}

/// The cache asks a commit's holder for room through a callback of the group.
/// That is not a holder that can submit it.
#[test]
fn a_request_for_a_commit_does_not_keep_a_failed_commits_blocks() {
    let device = Arc::new(RecordingDevice::default());
    let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
    let (asked, identity) = (Arc::downgrade(&cache), device.identity());
    let group = WriteGroup::hold(&*device, Arc::new(move || {
        asked.upgrade().unwrap().forget_device(identity);
    }));
    cache.write(&*device, group.clone(), 1, &[9; SIZE]).unwrap();
    drop(group);
    cache.release_clean();
    assert_eq!(cache.status(&*device, 1), None);
}

#[test]
fn flush_orders_later_writes() {
    for hold in [false, true] {
        flush_ordering(hold);
    }
}

fn flush_ordering(hold: bool) {
    let device = Arc::new(RecordingDevice::default());
    let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    if hold {
        cache.write(&*device, group.clone(), 1, &[1; SIZE]).unwrap();
        cache.write(&*device, group.clone(), 3, &[3; SIZE]).unwrap();
    }
    device.hold(true, true);
    let earlier = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("earlier", move || {
            if hold {
                c.submit(&*d, &group).wait().unwrap();
            } else {
                c.write(&*d, WriteGroup::WriteThrough, 1, &[1; SIZE])
                    .unwrap();
            }
        })
    };
    device.until(|e| e.contains(&Event::Issue(Op::Write(1))));
    let flush = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("flusher", move || c.flush(&*d).unwrap())
    };
    // Either a correct cache is waiting for the earlier write, or the unordered
    // implementation has already sent the device flush. Neither path uses sleeps.
    device.until(|e| {
        e.contains(&Event::Waiting("flusher".into())) || e.contains(&Event::Issue(Op::Flush))
    });
    let later = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("later", move || {
            c.write(&*d, WriteGroup::WriteThrough, 2, &[2; SIZE])
                .unwrap()
        })
    };
    device.until(|e| {
        e.contains(&Event::Waiting("later".into())) || e.contains(&Event::Issue(Op::Write(2)))
    });
    let while_draining = device.events();
    device.hold(false, true);
    device.until(|e| e.contains(&Event::Issue(Op::Flush)));
    let while_flushing = device.events();
    // Release and join before asserting, including on the unordered baseline.
    device.hold(false, false);
    earlier.join().unwrap();
    flush.join().unwrap();
    later.join().unwrap();
    assert!(
        !while_draining.contains(&Event::Issue(Op::Flush)),
        "flush overtook an issued write: {while_draining:?}"
    );
    assert!(
        !while_draining.contains(&Event::Issue(Op::Write(2))),
        "later write passed a draining flush: {while_draining:?}"
    );
    assert!(
        !while_flushing.contains(&Event::Issue(Op::Write(2))),
        "later write passed an open device flush: {while_flushing:?}"
    );
    let events = device.events();
    let at = |event| events.iter().position(|e| *e == event).unwrap();
    assert!(at(Event::Complete(Op::Write(1))) < at(Event::Issue(Op::Flush)));
    if hold {
        assert!(at(Event::Complete(Op::Write(3))) < at(Event::Issue(Op::Flush)));
    }
    assert!(at(Event::Complete(Op::Flush)) < at(Event::Issue(Op::Write(2))));
}

#[test]
fn write_through_completes_before_return() {
    let device = Arc::new(RecordingDevice::default());
    let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
    device.hold(true, false);
    let writer = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("writer", move || {
            c.write(&*d, WriteGroup::WriteThrough, 1, &[0x5a; SIZE])
                .unwrap();
            d.record(Event::Returned(Op::Write(1)));
        })
    };
    device.until(|e| {
        e.contains(&Event::Issue(Op::Write(1))) || e.contains(&Event::Returned(Op::Write(1)))
    });
    let held = device.events();
    device.hold(false, false);
    writer.join().unwrap();
    assert!(
        !held.contains(&Event::Returned(Op::Write(1))),
        "write returned with device operation open: {held:?}"
    );
    assert_eq!(
        device.events(),
        vec![
            Event::Issue(Op::Write(1)),
            Event::Complete(Op::Write(1)),
            Event::Returned(Op::Write(1)),
        ]
    );
    let mut bytes = [0; SIZE];
    device.read_block(1, &mut bytes).unwrap();
    assert_eq!(bytes, [0x5a; SIZE]);
}

#[test]
fn write_counters_stamp_on_completion() {
    for hold in [false, true] {
        for fail in [false, true] {
            let device = Arc::new(RecordingDevice::default());
            let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
            let group = WriteGroup::hold(&*device, Arc::new(|| {}));
            if hold {
                cache.write(&*device, group.clone(), 1, &[1; SIZE]).unwrap();
            }
            let before = cache.counters();
            device.fail_write(if fail { Some(1) } else { None });
            device.hold(true, false);
            let writer = {
                let (c, d) = (cache.clone(), device.clone());
                spawn("counter-writer", move || {
                    let result = if hold {
                        c.submit(&*d, &group).wait()
                    } else {
                        c.write(&*d, WriteGroup::WriteThrough, 1, &[1; SIZE])
                    };
                    assert_eq!(result, if fail { Err(BlockError::IoError) } else { Ok(()) });
                })
            };
            device.until(|e| e.contains(&Event::Issue(Op::Write(1))));
            let held = cache.counters();
            // Read the public report so this check also runs on the pre-gauge code.
            let pending = crate::cache_report::try_render(&held).unwrap()
                .lines()
                .find_map(|line| {
                    let mut fields = line.split_whitespace();
                    (fields.next() == Some("pending_writes")).then(|| {
                        (fields.next().unwrap().parse::<u64>().unwrap(),
                         fields.next().unwrap().parse::<u64>().unwrap())
                    })
                });
            device.hold(false, false);
            writer.join().unwrap();
            let after = cache.counters();
            assert_eq!(held.device_writes, before.device_writes,
                "counted an open write: hold={hold}, fail={fail}");
            let (pending_count, raised_sequence) = pending.expect("pending_writes gauge");
            assert_eq!(pending_count, 1);
            assert_eq!(after.device_writes.count, before.device_writes.count + 1);
            assert!(after.device_writes.sequence > raised_sequence);
            let report = crate::cache_report::try_render(&after).unwrap();
            let pending: Vec<_> = report.lines()
                .find(|line| line.starts_with("pending_writes "))
                .unwrap().split_whitespace().collect();
            assert_eq!(pending[1], "0");
            assert!(pending[2].parse::<u64>().unwrap() > raised_sequence);
        }
    }
}

#[test]
fn lru_evicts_within_bound() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 3 * CHARGED_SIZE);
    let mut bytes = [0; SIZE];
    for block in [1, 2, 3] {
        cache.read(&*device, block, &mut bytes).unwrap();
        assert!(cache.resident_bytes() <= 3 * CHARGED_SIZE);
    }
    let pinned = cache.pin(&*device, 1).expect("pin resident block");
    cache.read(&*device, 2, &mut bytes).unwrap(); // 3 is LRU, 1 is pinned.
    cache.read(&*device, 4, &mut bytes).unwrap();
    assert_eq!(cache.resident_bytes(), 3 * CHARGED_SIZE);
    let before = cache.counters();
    cache.read(&*device, 1, &mut bytes).unwrap();
    cache.read(&*device, 2, &mut bytes).unwrap();
    assert_eq!(cache.counters().device_reads, before.device_reads);
    cache.read(&*device, 3, &mut bytes).unwrap();
    assert_eq!(
        cache.counters().device_reads.count,
        before.device_reads.count + 1
    );
    assert_eq!(&pinned[..], &[0; SIZE]);
    // Retained snapshots still count after a write replaces their cache key.
    cache
        .write(&*device, WriteGroup::WriteThrough, 1, &[9; SIZE])
        .unwrap();
    assert_eq!(&pinned[..], &[0; SIZE]);
    for block in 5..12 {
        cache.read(&*device, block, &mut bytes).unwrap();
        assert!(cache.resident_bytes() <= 3 * CHARGED_SIZE);
    }
    drop(pinned);
    assert!(cache.resident_bytes() <= 3 * CHARGED_SIZE);
}

#[test]
fn staging_a_sector_does_not_shift_the_live_cache() {
    use crate::buffer_cache::measurement::index_entry_moves;

    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 63 * CHARGED_SIZE);
    let mut bytes = [0; SIZE];
    for block in 1..64 {
        cache.read(&*device, block, &mut bytes).unwrap();
    }

    // Make a sector away from the insertion point the oldest. This forces
    // the full-cache write to both evict and insert into a full index leaf.
    for block in (1..64).filter(|&block| block != 40) {
        cache.read(&*device, block, &mut bytes).unwrap();
    }

    // BreenFS stages each sector before submitting its generation.
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    let before = index_entry_moves();
    cache.write(&*device, group.clone(), 0, &[0x5a; SIZE]).unwrap();
    let moved = index_entry_moves() - before;
    assert!(moved <= 16, "staging one sector shifted {moved} resident entries");

    assert_eq!(cache.status(&*device, 40), None);
    assert_eq!(cache.status(&*device, 1), Some(BufferStatus::Clean));
    assert_eq!(cache.status(&*device, 63), Some(BufferStatus::Clean));
    assert_eq!(cache.status(&*device, 0), Some(BufferStatus::Dirty));
    cache.submit(&*device, &group).wait().unwrap();
    assert_eq!(&**cache.pin(&*device, 0).unwrap(), &[0x5a; SIZE]);
}

#[test]
fn discarding_sparse_sectors_bounds_leaf_directory_churn() {
    use crate::buffer_cache::measurement::index_leaf_moves;

    let device = Arc::new(RecordingDevice::with_blocks(512));
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let mut bytes = [0; SIZE];
    for base in (0..512).step_by(16) {
        for block in base..base + 8 {
            cache.read(&*device, block, &mut bytes).unwrap();
        }
    }

    // Leave one resident sector from each original leaf, then invalidate
    // alternating survivors so removals reach the middle of the directory.
    for base in (0..512).step_by(16) {
        cache.discard_clean_range(&*device, base + 1, 7);
    }
    let sparse = cache.index_leaf_occupancy();
    let before = index_leaf_moves();
    for block in (16..512).step_by(32) {
        cache.discard_clean_range(&*device, block, 1);
    }
    let sparse_leaves: usize = sparse.iter().sum();
    let moved = index_leaf_moves() - before;
    eprintln!("sparse occupancy (1 through 8 entries): {sparse:?}; directory moves: {moved}");
    assert!(sparse_leaves <= 10, "{sparse_leaves} leaves for 32 entries");
    assert!(moved <= 16, "{moved} directory moves during sparse invalidation");
    for base in (0..512).step_by(32) {
        assert_eq!(cache.status(&*device, base), Some(BufferStatus::Clean));
        assert_eq!(cache.status(&*device, base + 16), None);
    }
    assert_eq!(cache.resident_bytes(), 16 * CHARGED_SIZE);
}

/// E3-10 (docs/plans/e3-page-cache.md 14): the bound is RAM/32 with the
/// 4 MiB floor and no maximum. On a 4 GiB model it is 128 MiB; the old bound,
/// capped at one eighth of the retired 64 MiB heap, was 8 MiB there.
#[test]
fn the_bound_is_a_thirty_second_of_ram_with_a_four_mib_floor() {
    use crate::buffer_cache::bound_for_memory;
    const MIB: usize = 1024 * 1024;
    for (memory, expected) in [
        (0, 4 * MIB),
        (128 * MIB, 4 * MIB),
        (256 * MIB, 8 * MIB),
        (2048 * MIB, 64 * MIB),
        (4096 * MIB, 128 * MIB),
        (16384 * MIB, 512 * MIB),
        (usize::MAX, usize::MAX / 32),
    ] {
        assert_eq!(bound_for_memory(memory), expected, "memory={memory}");
    }
}

#[test]
fn failed_verify_returns_eio_and_caches_nothing() {
    use crate::block::BlockError;
    let device = Arc::new(RecordingDevice::default());
    device.write_block(1, &[0x5a; SIZE]).unwrap();
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let mut bytes = [0; SIZE];
    let calls = std::cell::Cell::new(0);
    let result = cache.read_verified(&*device, 1, &mut bytes, |data| {
        calls.set(calls.get() + 1);
        assert_eq!(data, &[0x5a; SIZE]);
        false
    });
    assert_eq!(result, Err(BlockError::IoError));
    assert_eq!(calls.get(), 1);
    assert_eq!(cache.resident_bytes(), 0);
    assert!(cache.pin(&*device, 1).is_none());
    let refused = cache.counters();
    assert_eq!(refused.misses.count, 1);
    assert_eq!(refused.device_reads.count, 1);
    assert!(refused.misses.sequence < refused.device_reads.sequence);
    cache
        .read_verified(&*device, 1, &mut bytes, |_| {
            calls.set(calls.get() + 1);
            true
        })
        .unwrap();
    assert_eq!(bytes, [0x5a; SIZE]);
    assert_eq!(calls.get(), 2);
    let accepted = cache.counters();
    assert_eq!(accepted.misses.count, 2);
    assert_eq!(accepted.device_reads.count, 2);
    assert!(refused.device_reads.sequence < accepted.misses.sequence);
    assert!(accepted.misses.sequence < accepted.device_reads.sequence);
    cache
        .read_verified(&*device, 1, &mut bytes, |_| panic!("verify ran on hit"))
        .unwrap();
    let hit = cache.counters();
    assert_eq!(hit.hits.count, 1);
    assert_eq!(hit.device_reads, accepted.device_reads);
    assert!(accepted.device_reads.sequence < hit.hits.sequence);
}

#[test]
fn reader_waits_for_inflight_miss() {
    let device = Arc::new(RecordingDevice::default());
    device.write_block(1, &[0xa5; SIZE]).unwrap();
    let cache = Arc::new(BufferCache::with_capacity(
        HostWait::new(device.clone()),
        CHARGED_SIZE,
    ));
    device.hold_reads(true);
    let first = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("first-reader", move || {
            let mut bytes = [0; SIZE];
            c.read(&*d, 1, &mut bytes).unwrap();
            assert_eq!(bytes, [0xa5; SIZE]);
        })
    };
    device.until(|e| e.contains(&Event::Issue(Op::Read(1))));
    device.hold_wait_return(true);
    let second = {
        let (c, d) = (cache.clone(), device.clone());
        spawn("second-reader", move || {
            let mut bytes = [0; SIZE];
            c.read(&*d, 1, &mut bytes).unwrap();
            assert_eq!(bytes, [0xa5; SIZE]);
            d.record(Event::Returned(Op::Read(1)));
        })
    };
    device.until(|e| {
        e.contains(&Event::Waiting("second-reader".into()))
            || e.contains(&Event::Returned(Op::Read(1)))
    });
    let held = device.events();
    device.hold_reads(false);
    first.join().unwrap();
    device.until(|e| e.contains(&Event::WaitReturning("second-reader".into())));
    // Force another device to seek the entire budget while the awakened reader
    // has not taken its FIFO turn. Its first read's bytes must remain pinned.
    let pressure = RecordingDevice::default();
    let mut scratch = [0; SIZE];
    cache.read(&pressure, 2, &mut scratch).unwrap();
    let retained = cache.pin(&*device, 1).is_some();
    let resident = cache.resident_bytes();
    device.hold_wait_return(false);
    second.join().unwrap();
    assert!(retained, "evicted bytes belonging to an awakened reader");
    assert!(resident <= CHARGED_SIZE);
    assert!(!held.contains(&Event::Returned(Op::Read(1))));
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| **e == Event::Issue(Op::Read(1)))
            .count(),
        1
    );
    let counters = cache.counters();
    assert_eq!(counters.misses.count, 2);
    assert_eq!(counters.hits.count, 1);
    assert_eq!(counters.device_reads.count, 2);
    assert!(counters.misses.sequence < counters.device_reads.sequence);
    assert!(counters.device_reads.sequence < counters.hits.sequence);
}

#[test]
fn hold_writes_nothing_until_submit() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::new(HostWait::new(device.clone()));
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    let other = WriteGroup::hold(&*device, Arc::new(|| {}));
    cache.write(&*device, group.clone(), 1, &[1; SIZE]).unwrap();
    cache.write(&*device, group.clone(), 2, &[2; SIZE]).unwrap();
    cache.write(&*device, other.clone(), 3, &[3; SIZE]).unwrap();
    // A second dirty version replaces only this group's earlier bytes.
    cache.write(&*device, group.clone(), 2, &[9; SIZE]).unwrap();
    assert_eq!(cache.status(&*device, 2), Some(BufferStatus::Dirty));
    let mut bytes = [0; SIZE];
    cache.read(&*device, 2, &mut bytes).unwrap();
    assert_eq!(bytes, [9; SIZE]);
    cache.flush(&*device).unwrap();
    assert!(!device
        .events()
        .iter()
        .any(|e| matches!(e, Event::Issue(Op::Write(_)))));
    cache.submit(&*device, &group).wait().unwrap();
    for block in [1, 2] {
        assert_eq!(cache.status(&*device, block), Some(BufferStatus::Clean));
    }
    assert_eq!(cache.status(&*device, 3), Some(BufferStatus::Dirty));
    assert!(!device.events().contains(&Event::Issue(Op::Write(3))));
    device.read_block(2, &mut bytes).unwrap();
    assert_eq!(bytes, [9; SIZE]);
    cache.submit(&*device, &other).wait().unwrap();
    assert!(device.events().contains(&Event::Complete(Op::Write(3))));
}

#[test]
fn batch_wait_returns_after_device_writes() {
    for fail in [false, true] {
        let device = Arc::new(RecordingDevice::default());
        let cache = Arc::new(BufferCache::new(HostWait::new(device.clone())));
        let group = WriteGroup::hold(&*device, Arc::new(|| {}));
        // Separate runs (ledger 368): a failed run fails only its own entries,
        // and the other runs still complete before the batch returns.
        for block in [1, 3, 5] {
            cache
                .write(&*device, group.clone(), block, &[block as u8; SIZE])
                .unwrap();
        }
        device.fail_write(if fail { Some(1) } else { None });
        device.hold(true, false);
        let submitter = {
            let (c, d) = (cache.clone(), device.clone());
            spawn("batch", move || {
                let result = c.submit(&*d, &group).wait();
                d.record(Event::BatchReturned(result));
            })
        };
        device.until(|e| {
            e.contains(&Event::Issue(Op::Write(1)))
                || e.iter().any(|e| matches!(e, Event::BatchReturned(_)))
        });
        let held = device.events();
        let inflight = cache.status(&*device, 1);
        device.hold(false, false);
        submitter.join().unwrap();
        assert!(
            !held.iter().any(|e| matches!(e, Event::BatchReturned(_))),
            "batch returned before its held write: {held:?}"
        );
        assert_eq!(inflight, Some(BufferStatus::InFlight));
        let events = device.events();
        let returned = events
            .iter()
            .position(|e| matches!(e, Event::BatchReturned(_)))
            .unwrap();
        for block in [1, 3, 5] {
            let done = if fail && block == 1 {
                Event::Failed(Op::Write(block))
            } else {
                Event::Complete(Op::Write(block))
            };
            assert!(events.iter().position(|e| *e == done).unwrap() < returned);
            assert_eq!(
                cache.status(&*device, block),
                Some(if fail && block == 1 {
                    BufferStatus::Failed
                } else {
                    BufferStatus::Clean
                })
            );
        }
        assert_eq!(
            events[returned],
            Event::BatchReturned(if fail {
                Err(BlockError::IoError)
            } else {
                Ok(())
            })
        );
        if fail {
            assert!(cache.pin(&*device, 1).is_none());
            assert_eq!(
                cache.read(&*device, 1, &mut [0; SIZE]),
                Err(BlockError::IoError)
            );
        }
    }
}

#[test]
fn pressure_asks_holder_to_commit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let device = Arc::new(RecordingDevice::default());
    let cache = Arc::new(BufferCache::with_capacity(
        HostWait::new(device.clone()),
        CHARGED_SIZE,
    ));
    let requests = Arc::new(AtomicUsize::new(0));
    let group = WriteGroup::hold(&*device, {
        let (c, d, requests) = (Arc::downgrade(&cache), device.clone(), requests.clone());
        Arc::new(move || {
            // Reenter cache and device admission: the callback holds neither.
            c.upgrade().unwrap().flush(&*d).unwrap();
            requests.fetch_add(1, Ordering::SeqCst);
        })
    });
    cache.write(&*device, group.clone(), 1, &[1; SIZE]).unwrap();
    for _ in 0..2 {
        cache.read(&*device, 2, &mut [0; SIZE]).unwrap();
        assert_eq!(
            cache.write(&*device, group.clone(), 3, &[3; SIZE]),
            Err(BlockError::OutOfMemory)
        );
    }
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(cache.resident_bytes(), CHARGED_SIZE);
    assert!(!device
        .events()
        .iter()
        .any(|e| matches!(e, Event::Issue(Op::Write(_)))));
    assert_eq!(cache.status(&*device, 1), Some(BufferStatus::Dirty));
    cache.submit(&*device, &group).wait().unwrap();
    cache.write(&*device, group.clone(), 3, &[3; SIZE]).unwrap();
    cache.read(&*device, 4, &mut [0; SIZE]).unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(cache.status(&*device, 3), Some(BufferStatus::Dirty));
}

#[test]
fn review_metadata_is_charged_before_admission() {
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), SIZE);
    cache.read(&*device, 1, &mut [0; SIZE]).unwrap();
    assert!(cache.pin(&*device, 1).is_none(), "payload-only budget retained an uncharged index and buffer");
    assert_eq!(cache.resident_bytes(), 0);
}

/// The reclaim hook (E1 plan, 7.3): clean, unpinned entries from the cold end
/// only, a bounded number of visits, and no wait for a held state lock.
#[test]
fn shrink_drops_clean_unpinned_entries_from_the_cold_end() {
    use crate::buffer_cache::{measurement::shrink_visits, SHRINK_BATCH};
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 * CHARGED_SIZE);
    let mut bytes = [0; SIZE];
    // Cold to hot: 1 and 2 (pinned), then 3 to 20; 3 then becomes dirty.
    cache.read(&*device, 1, &mut bytes).unwrap();
    cache.read(&*device, 2, &mut bytes).unwrap();
    let pins = [cache.pin(&*device, 1).unwrap(), cache.pin(&*device, 2).unwrap()];
    for block in 3..=20 {
        cache.read(&*device, block, &mut bytes).unwrap();
    }
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    cache.write(&*device, group, 3, &[3; SIZE]).unwrap();

    // A sector entry is a slab object and holds no frame (#3392 review), so
    // a shrink of one frame returns 0 frames and visits its whole bound: 1
    // and 2 (pinned, kept), then 4 on (3 is dirty, so not on the LRU), dropped.
    use crate::fail_alloc::page_aligned_bytes;
    let frames = page_aligned_bytes();
    let before = shrink_visits();
    assert_eq!(cache.shrink(1), 0, "the shrink counted slab bytes as frames");
    assert_eq!(page_aligned_bytes(), frames);
    assert_eq!(shrink_visits() - before, (1 + SHRINK_BATCH) as u64);
    let freed = 4..4 + SHRINK_BATCH as u64 - 1;
    for block in 1..=freed.end {
        let status = match block {
            3 => Some(BufferStatus::Dirty),
            _ if freed.contains(&block) => None,
            _ => Some(BufferStatus::Clean),
        };
        assert_eq!(cache.status(&*device, block), status, "block {block}");
    }
    drop(pins);

    // A held state lock: 0 frames, at once, and 0 entries removed.
    let held = cache.hold_state();
    assert_eq!(cache.shrink(4), 0);
    drop(held);
    assert_eq!(cache.status(&*device, freed.end), Some(BufferStatus::Clean));

    // Pinned entries at the cold end end the scan at its visit bound.
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 * CHARGED_SIZE);
    let mut pins = Vec::new();
    for block in 1..=12 {
        cache.read(&*device, block, &mut bytes).unwrap();
        pins.push(cache.pin(&*device, block).unwrap());
    }
    for block in 13..=20 {
        cache.read(&*device, block, &mut bytes).unwrap();
    }
    let before = shrink_visits();
    assert_eq!(cache.shrink(1), 0);
    assert_eq!(shrink_visits() - before, (1 + SHRINK_BATCH) as u64);
    assert_eq!(cache.status(&*device, 13), Some(BufferStatus::Clean));
}

/// A suite's memory reading (DEV-139) first has the cache give back its
/// clean, unpinned entries, by the shrinker's rule, over the whole LRU and
/// not a shrinker's bounded batch. Pinned and dirty entries stay, with their
/// charge, so memory the cache cannot give back still counts. Each released
/// entry's buffer is dropped: the resident charge falls only when its
/// `Buffer` does.
///
/// The release also says what it kept: an entry in use, in flight or dirty
/// could be given back before the next reading, so a reading taken after a
/// release that kept one is no baseline (the review of #3421). For a dirty
/// entry it asks the holder for a commit, as a full cache does, so the
/// entry can become clean and go at the next release.
#[test]
fn release_clean_drops_every_clean_unpinned_entry() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const SECTORS: u64 = 150;
    let device = Arc::new(RecordingDevice::with_blocks(SECTORS + 1));
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 256 * CHARGED_SIZE);
    let mut bytes = [0; SIZE];
    for block in 1..=SECTORS {
        cache.read(&*device, block, &mut bytes).unwrap();
    }
    // Block 1 at the cold end and block 100 within the walk are pinned; 3 is dirty.
    let pins = [cache.pin(&*device, 1).unwrap(), cache.pin(&*device, 100).unwrap()];
    let commits = Arc::new(AtomicUsize::new(0));
    let requests = commits.clone();
    let group = WriteGroup::hold(&*device, Arc::new(move || {
        requests.fetch_add(1, Ordering::Relaxed);
    }));
    cache.write(&*device, group, 3, &[3; SIZE]).unwrap();
    assert_eq!(cache.resident_bytes(), SECTORS as usize * CHARGED_SIZE);

    let release = cache.release_clean();
    assert_eq!((release.released, release.kept), (SECTORS as usize - 3, 3), "2 pinned and 1 dirty entry stay");
    assert_eq!(commits.load(Ordering::Relaxed), 1, "the release did not ask the dirty entry's holder for a commit");
    for block in 1..=SECTORS {
        let status = match block {
            1 | 100 => Some(BufferStatus::Clean),
            3 => Some(BufferStatus::Dirty),
            _ => None,
        };
        assert_eq!(cache.status(&*device, block), status, "block {block}");
    }
    assert_eq!(cache.resident_bytes(), 3 * CHARGED_SIZE, "a released entry kept its buffer");
    assert!(pins.iter().all(|pin| pin.iter().all(|&byte| byte == 0)));

    // Unpinned, the two clean entries go too; the dirty one stays.
    drop(pins);
    let release = cache.release_clean();
    assert_eq!((release.released, release.kept), (2, 1));
    assert_eq!(cache.resident_bytes(), CHARGED_SIZE);
    assert_eq!(cache.status(&*device, 3), Some(BufferStatus::Dirty));
    let release = cache.release_clean();
    assert_eq!((release.released, release.kept), (0, 1), "a dirty entry is kept until its commit");
}

#[test]
fn release_clean_returns_leaf_directory_bytes_to_baseline() {
    const SECTORS: usize = 1024;
    let device = Arc::new(RecordingDevice::with_blocks(SECTORS as u64));
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), SECTORS * CHARGED_SIZE);
    let baseline = cache.leaf_directory_bytes();
    let mut bytes = vec![0; SECTORS * SIZE];

    cache.read(&*device, 0, &mut bytes[..SIZE]).unwrap();
    let first_leaf = cache.leaf_directory_bytes();
    cache.read_blocks(&*device, 1, SECTORS - 1, &mut bytes[SIZE..]).unwrap();
    assert!(cache.leaf_directory_bytes() > first_leaf);

    let release = cache.release_clean();
    assert_eq!((release.released, release.kept), (SECTORS, 0));
    assert_eq!(cache.leaf_directory_bytes(), baseline);
}

/// A device of 16 KiB blocks, as BreenFS's node view is: block n holds n.
struct Nodes;
const NODE: usize = 16 * 1024;
impl BlockDevice for Nodes {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        buf[..NODE].fill(block as u8);
        Ok(())
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        Ok(())
    }
    fn block_size(&self) -> usize {
        NODE
    }
    fn num_blocks(&self) -> u64 {
        64
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

/// E3-10 (docs/plans/e3-page-cache.md 14): a cached 16 KiB node is an order-2
/// block of frames, and the shrinker gives clean nodes' frames back, under
/// `try_lock`: 0 frames while the state lock is held. The host stands frames
/// in with page-aligned allocations. Red on the old tree, whose buffers were
/// heap vectors: three cached nodes held 0 frames.
#[test]
fn the_shrinker_returns_the_frames_of_clean_nodes() {
    use crate::fail_alloc::page_aligned_bytes;
    const FRAME: isize = 4096;
    let trace = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(trace), 64 * NODE);
    let before = page_aligned_bytes();
    let mut bytes = vec![0; NODE];
    for node in 1..=3 {
        cache.read(&Nodes, node, &mut bytes).unwrap();
        assert!(bytes.iter().all(|&byte| byte == node as u8), "node {node}");
    }
    assert_eq!(page_aligned_bytes() - before, 12 * FRAME, "three cached nodes are not twelve frames");
    // Node 1 is the coldest, and pinned: the shrinker passes it and takes node 2.
    let pin = cache.pin(&Nodes, 1).unwrap();
    let held = cache.hold_state();
    assert_eq!(cache.shrink(4), 0, "the shrinker waited for the state lock");
    drop(held);
    assert_eq!(page_aligned_bytes() - before, 12 * FRAME);
    assert_eq!(cache.shrink(4), 4);
    assert_eq!(page_aligned_bytes() - before, 8 * FRAME, "the shrink returned no frame");
    for (node, status) in [(1, Some(BufferStatus::Clean)), (2, None), (3, Some(BufferStatus::Clean))] {
        assert_eq!(cache.status(&Nodes, node), status, "node {node}");
    }
    assert!(pin.iter().all(|&byte| byte == 1));
    drop(pin);
    drop(cache);
    assert_eq!(page_aligned_bytes(), before, "a dropped cache kept frames");
}

/// The shrinker counts only the frames it gives back (#3392 review). The
/// cold sector entries are slab objects whose charges pass two frames'
/// bytes, so a shrink of two frames must go past them to the node behind
/// them, within its visit bound. Red on 15cfa3fde, which counted each
/// entry's charge as frames and stopped at the sectors with 0 frames returned.
#[test]
fn the_shrinker_counts_only_the_frames_it_returns() {
    use crate::buffer_cache::SHRINK_BATCH;
    use crate::fail_alloc::page_aligned_bytes;
    const FRAME: isize = 4096;
    let device = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 * NODE);
    let sectors = (2 * FRAME as usize).div_ceil(CHARGED_SIZE) as u64;
    assert!((sectors as usize) < 2 + SHRINK_BATCH, "the node must be within the visit bound");
    let mut sector = [0; SIZE];
    for block in 1..=sectors {
        cache.read(&*device, block, &mut sector).unwrap();
    }
    cache.read(&Nodes, 1, &mut vec![0; NODE]).unwrap();
    let before = page_aligned_bytes();
    assert_eq!(cache.shrink(2), 4);
    assert_eq!(before - page_aligned_bytes(), 4 * FRAME, "the shrink returned the frames it reported");
    assert_eq!(cache.status(&Nodes, 1), None, "the node behind the sectors stayed");
}

/// The waiting step's walk of the cache for an order-2 request (DEV-280,
/// review of #3582): 20 pinned nodes at the cold end, as readers queued
/// behind a device admission hold them, and one unpinned node behind them.
/// The walk passes the pinned nodes without spending itself on them and
/// gives back the unpinned node's four frames, the block the request needs.
/// Red at d3d570440, where the waiting step asked the cache's shrinker,
/// which visits at most its target plus `SHRINK_BATCH` entries: the pinned
/// nodes ended it with 0 frames, and a BreenFS metadata buffer was refused.
#[test]
fn a_waiting_walk_frees_the_node_behind_more_pinned_nodes_than_a_shrink_visits() {
    use crate::fail_alloc::page_aligned_bytes;
    const FRAME: isize = 4096;
    let trace = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(trace), 64 * NODE);
    let mut bytes = vec![0; NODE];
    let mut pins = Vec::new();
    for node in 1..=20 {
        cache.read(&Nodes, node, &mut bytes).unwrap();
        pins.push(cache.pin(&Nodes, node).unwrap());
    }
    cache.read(&Nodes, 21, &mut bytes).unwrap();
    let before = page_aligned_bytes();
    assert_eq!(cache.reclaim_for_allocation(4, |_| true), 4, "frames the walk gave back");
    assert_eq!(before - page_aligned_bytes(), 4 * FRAME, "the walk returned the frames it reported");
    assert_eq!(cache.status(&Nodes, 21), None, "the unpinned node behind the pinned ones stayed");
    for node in 1..=20 {
        assert_eq!(cache.status(&Nodes, node), Some(BufferStatus::Clean), "pinned node {node}");
    }
    drop(pins);
}

/// A DMA32 request's waiting walk (DEV-280 (C), review of #3582): node 1
/// at the cold end lies outside the zones the request can use (its frames
/// stand for NORMAL's), node 2 inside. The walk gives back node 2's four
/// frames and keeps node 1, whose frames the device could not use. Red at
/// d3d570440, where the waiting step's shrink dropped entries whatever their
/// zone, so a 32-bit xHCI controller's DMA32 request evicted NORMAL's cache
/// and those frames counted toward continuing the retry.
#[test]
fn a_waiting_walk_keeps_the_nodes_outside_its_requests_zones() {
    let trace = Arc::new(RecordingDevice::default());
    let cache = BufferCache::with_capacity(HostWait::new(trace), 64 * NODE);
    let mut bytes = vec![0; NODE];
    cache.read(&Nodes, 1, &mut bytes).unwrap();
    let outside = cache.pin(&Nodes, 1).unwrap().as_ptr() as u64 / 4096;
    cache.read(&Nodes, 2, &mut bytes).unwrap();
    assert_eq!(cache.reclaim_for_allocation(4, |pfn| pfn != outside), 4, "frames the walk gave back");
    assert_eq!(cache.status(&Nodes, 1), Some(BufferStatus::Clean), "the walk dropped a node outside the request's zones");
    assert_eq!(cache.status(&Nodes, 2), None, "the node inside the request's zones stayed");
}

// DEV-297(6): a commit visits its own staged buffers, not the whole cache
// of the device, and still writes them in LBA order. Staging order,
// an in-place rewrite, a rewrite behind a pin and a peer group's buffer
// must not change which blocks it writes or how many entries it visits.
#[test]
fn a_commit_visits_only_its_groups_staged_buffers() {
    use crate::buffer_cache::measurement::{commit_visits, commits};
    let device = Arc::new(RecordingDevice::with_blocks(2048));
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 << 20);
    for block in 0..1500 {
        cache.read(&*device, block, &mut [0; SIZE]).unwrap();
    }
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    let other = WriteGroup::hold(&*device, Arc::new(|| {}));
    for block in [1900, 1100, 1300] {
        cache.write(&*device, group.clone(), block, &[block as u8; SIZE]).unwrap();
    }
    cache.write(&*device, other.clone(), 1200, &[7; SIZE]).unwrap();
    cache.write(&*device, group.clone(), 1100, &[1; SIZE]).unwrap();
    let pinned = cache.pin(&*device, 1300).unwrap();
    cache.write(&*device, group.clone(), 1300, &[3; SIZE]).unwrap();
    let (commits_before, visits_before) = (commits(), commit_visits());
    cache.submit(&*device, &group).wait().unwrap();
    assert_eq!(commits() - commits_before, 1);
    assert_eq!(commit_visits() - visits_before, 3, "entries visited by one commit");
    let written: Vec<_> = device
        .events()
        .iter()
        .filter_map(|e| match e { Event::Issue(Op::Write(block)) => Some(*block), _ => None })
        .collect();
    assert_eq!(written, [1100, 1300, 1900]);
    assert_eq!(pinned[..], [1300u16 as u8; SIZE]);
    let mut bytes = [0; SIZE];
    device.read_block(1300, &mut bytes).unwrap();
    assert_eq!(bytes, [3; SIZE]);
    assert_eq!(cache.status(&*device, 1200), Some(BufferStatus::Dirty));
    // The next commit starts from an empty list.
    cache.write(&*device, group.clone(), 1100, &[2; SIZE]).unwrap();
    let visits_before = commit_visits();
    cache.submit(&*device, &group).wait().unwrap();
    assert_eq!(commit_visits() - visits_before, 1);
    assert_eq!(cache.status(&*device, 1100), Some(BufferStatus::Clean));
    assert_eq!(cache.status(&*device, 1200), Some(BufferStatus::Dirty));
}

// With the coalescing workspace refused, the commit still drains exactly
// its staged blocks, one call each, in LBA order, from its list.
#[test]
fn a_refused_commit_workspace_drains_the_staged_list_in_order() {
    use crate::buffer_cache::measurement::commit_visits;
    use crate::fail_alloc::fail_nth;
    let device = Arc::new(RecordingDevice::with_blocks(1024));
    let cache = BufferCache::with_capacity(HostWait::new(device.clone()), 64 << 20);
    for block in 0..600 {
        cache.read(&*device, block, &mut [0; SIZE]).unwrap();
    }
    let group = WriteGroup::hold(&*device, Arc::new(|| {}));
    let other = WriteGroup::hold(&*device, Arc::new(|| {}));
    // 41 blocks, an odd chain length, staged out of order: the in-place
    // sort must merge runs of widths 1 to 32, including a short last run.
    let mut staged: Vec<u64> = vec![900, 101, 100, 500];
    staged.extend((0..37).map(|i| 700 + 2 * ((i * 17) % 37)));
    for &block in &staged {
        cache.write(&*device, group.clone(), block, &[block as u8; SIZE]).unwrap();
    }
    cache.write(&*device, other.clone(), 300, &[3; SIZE]).unwrap();
    let visits = commit_visits();
    let (result, refused) = fail_nth(0, || cache.submit(&*device, &group).wait());
    assert_eq!((result, refused), (Ok(()), true));
    assert_eq!(commit_visits() - visits, staged.len() as u64);
    let written: Vec<_> = device
        .events()
        .iter()
        .filter_map(|e| match e { Event::Issue(Op::Write(block)) => Some(*block), _ => None })
        .collect();
    staged.sort_unstable();
    assert_eq!(written, staged, "one call per block, in LBA order");
    assert_eq!(cache.status(&*device, 300), Some(BufferStatus::Dirty));
    // The list is empty afterwards: the next commit writes only a new stage.
    cache.write(&*device, group.clone(), 7, &[7; SIZE]).unwrap();
    let visits = commit_visits();
    cache.submit(&*device, &group).wait().unwrap();
    assert_eq!(commit_visits() - visits, 1);
}
