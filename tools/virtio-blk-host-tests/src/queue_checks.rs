//! The production queue against the host device.

use crate::blk_queue::{
    request_type, status, BlkQueue, ChainStorage, DmaMemory, Drain, Limits, RangeTable, Request, RequestError,
    SubmitError, split_layout, split_queue_size, SplitLayout, FRAME_BYTES, MAX_SEGMENTS,
};
use crate::device::{self, Device, Dma, Handle, Ring, Taken};
use crate::line::Place;
use std::pin::Pin;

const SIZE: u16 = 16;
const DISK_SECTORS: usize = 1024;
const MODERN: Limits = Limits { seg_max: 0, size_max: 0, exact_used_len: true };

/// Slot 0 and slot 2 have frames far apart (slot 2's in descending order);
/// slot 1's two frames are physically adjacent.
fn storage() -> Vec<ChainStorage> {
    let frames: [&[u64]; 3] = [&[0x10_000, 0x30_000], &[0x50_000, 0x51_000], &[0x70_000, 0x20_000]];
    frames
        .iter()
        .enumerate()
        .map(|(index, list)| {
            let mut chain = ChainStorage::EMPTY;
            chain.header = 0x1000 + 16 * index as u64;
            chain.status = 0x2000 + 16 * index as u64;
            chain.frames[..list.len()].copy_from_slice(list);
            chain.frame_count = list.len();
            chain
        })
        .collect()
}

fn setup(limits: Limits) -> (Handle, Device, BlkQueue<Ring>, Dma) {
    let mem = device::shared(SIZE);
    let dev = Device::new(&mem, DISK_SECTORS);
    let queue = BlkQueue::new(Ring(mem.clone()), SIZE, limits, &storage()).expect("queue setup");
    (mem.clone(), dev, queue, Dma(mem))
}

fn pattern(round: usize, slot: usize, len: usize) -> Vec<u8> {
    (0..len).map(|i| (round * 7 + slot * 31 + i * 13 + i / 512) as u8).collect()
}

/// The device's return order for a window of three chains.
fn order(round: usize) -> [usize; 3] {
    let rotate = round % 3;
    let mut order = [rotate, (rotate + 1) % 3, (rotate + 2) % 3];
    if round % 2 == 1 {
        order.reverse();
    }
    order
}

fn by_head(taken: &[Taken], head: u16) -> &Taken {
    taken.iter().find(|chain| chain.head == head).expect("device took the chain")
}

#[test]
fn chains_over_fragmented_frames_complete_out_of_order_across_index_wrap() {
    let (mem, mut dev, mut queue, mut dma) = setup(MODERN);
    let mut model = vec![0u8; DISK_SECTORS * 512];
    // Six chains a round: the 16-bit indices wrap more than once.
    let rounds = 11_000;
    let mut chains_seen = 0usize;
    for round in 0..rounds {
        let full = round % 997 == 0;
        let len = if full { 8192 } else { 512 };
        let sectors: Vec<u64> = (0..3).map(|slot| ((round * 48 + slot * 16) % (DISK_SECTORS - 16)) as u64).collect();
        let failing = if round % 5 == 0 { Some(order(round)[1]) } else { None };

        // A window of three writes, made visible by one index store.
        let slots: Vec<usize> = (0..3).map(|_| queue.reserve(7).expect("a free slot")).collect();
        assert_eq!(slots, [0, 1, 2]);
        assert_eq!(queue.reserve(7), None, "every slot is in use");
        let mut heads = [0u16; 3];
        for slot in 0..3 {
            let data = pattern(round, slot, len);
            heads[slot] = queue.submit(&mut dma, slot, request_type::OUT, sectors[slot], Some(&data), len).unwrap();
        }
        let stores = mem.borrow().idx_stores.len();
        assert!(queue.publish());
        assert!(!queue.publish(), "nothing new to publish");
        {
            let shared = mem.borrow();
            assert_eq!(shared.idx_stores.len(), stores + 1, "one index store per window");
            assert!(shared.idx_stores.last().unwrap().1, "barrier before the index store");
        }
        let taken = dev.take();
        assert_eq!(taken.len(), 3);
        chains_seen += 3;
        for slot in 0..3 {
            let chain = by_head(&taken, heads[slot]);
            assert_eq!((chain.kind, chain.sector), (request_type::OUT, sectors[slot]));
            let bytes: u32 = chain.data.iter().map(|d| d.len).sum();
            assert_eq!(bytes as usize, len);
            if full {
                // Adjacent frames share one descriptor; the others take one each.
                assert_eq!(chain.data.len(), if slot == 1 { 1 } else { 2 }, "slot {slot} segments");
                assert_eq!(chain.data[0].addr, storage()[slot].frames[0]);
            }
        }
        assert_eq!(queue.free_descriptors(), SIZE - if full { 11 } else { 9 });

        // The device returns them out of order; one may fail.
        let mut drained = Vec::new();
        for (step, &slot) in order(round).iter().enumerate() {
            let result = if failing == Some(slot) { status::IOERR } else { status::OK };
            dev.complete(by_head(&taken, heads[slot]), result, None);
            if step == 0 {
                assert_eq!(queue.drain(&mut dma, |s, _| drained.push(s)), Drain::Completed(1));
            }
        }
        assert_eq!(queue.drain(&mut dma, |s, _| drained.push(s)), Drain::Completed(2));
        assert_eq!(drained, order(round), "completions follow the device's order");
        assert_eq!(queue.free_descriptors(), SIZE, "every descriptor credit is back");
        assert_eq!(queue.drain(&mut dma, |_, _| panic!("nothing new")), Drain::Completed(0));
        for slot in 0..3 {
            let result = queue.finish(&mut dma, slot, None);
            if failing == Some(slot) {
                assert_eq!(result, Err(RequestError::Media), "slot {slot}'s own status");
            } else {
                assert_eq!(result, Ok(()), "slot {slot}'s own status");
                let at = sectors[slot] as usize * 512;
                model[at..at + len].copy_from_slice(&pattern(round, slot, len));
            }
        }
        assert_eq!(dev.disk, model);

        // Read the ranges back, returned in another order. In rounds divisible by
        // 11, one read's used length is short, which fails that read alone.
        let short = if round % 11 == 0 { Some(order(round + 1)[2]) } else { None };
        let slots: Vec<usize> = (0..3).map(|_| queue.reserve(7).unwrap()).collect();
        assert_eq!(slots, [0, 1, 2]);
        for slot in 0..3 {
            heads[slot] = queue.submit(&mut dma, slot, request_type::IN, sectors[slot], None, len).unwrap();
        }
        assert!(queue.publish());
        let taken = dev.take();
        chains_seen += 3;
        for &slot in order(round + 1).iter() {
            let chain = by_head(&taken, heads[slot]);
            dev.complete(chain, status::OK, if short == Some(slot) { Some(len as u32) } else { None });
        }
        let mut drained = Vec::new();
        assert_eq!(queue.drain(&mut dma, |s, _| drained.push(s)), Drain::Completed(3));
        assert_eq!(drained, order(round + 1));
        for slot in 0..3 {
            let mut out = vec![0xa5u8; len];
            let result = queue.finish(&mut dma, slot, Some(&mut out));
            if short == Some(slot) {
                assert_eq!(result, Err(RequestError::UsedLength(len as u32)));
                assert!(out.iter().all(|b| *b == 0xa5), "a failed read supplies no bytes");
            } else {
                assert_eq!(result, Ok(()));
                let at = sectors[slot] as usize * 512;
                assert_eq!(out, model[at..at + len], "round {round} slot {slot} data");
            }
        }
        assert_eq!(queue.free_slots(), 3);
        assert_eq!(queue.outstanding(), 0);
    }
    assert!(chains_seen > 65_536, "the 16-bit ring indices wrapped");
    assert_eq!(queue.published_idx(), chains_seen as u16);
    assert_eq!(queue.last_used(), chains_seen as u16);
}

#[test]
fn a_legacy_device_used_length_is_ignored() {
    let legacy = Limits { exact_used_len: false, ..MODERN };
    let (_mem, mut dev, mut queue, mut dma) = setup(legacy);
    assert_eq!(queue.size(), SIZE);
    dev.disk[..512].fill(0x5c);
    let slot = queue.reserve(7).unwrap();
    let head = queue.submit(&mut dma, slot, request_type::IN, 0, None, 512).unwrap();
    queue.publish();
    let taken = dev.take();
    dev.complete(by_head(&taken, head), status::OK, Some(0));
    assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(1));
    let mut out = vec![0; 512];
    assert_eq!(queue.finish(&mut dma, slot, Some(&mut out)), Ok(()));
    assert!(out.iter().all(|b| *b == 0x5c));
}

#[test]
fn an_abandoned_chain_keeps_its_memory_and_a_stale_used_entry_completes_nothing() {
    let (mem, mut dev, mut queue, mut dma) = setup(MODERN);
    // Two chains on the device, a third reserved but not issued.
    let a = queue.reserve(7).unwrap();
    let b = queue.reserve(7).unwrap();
    let c = queue.reserve(7).unwrap();
    let data = pattern(1, a, 8192);
    let head_a = queue.submit(&mut dma, a, request_type::OUT, 8, Some(&data), 8192).unwrap();
    let head_b = queue.submit(&mut dma, b, request_type::IN, 64, None, 4096).unwrap();
    queue.publish();
    let taken = dev.take();
    assert_eq!((queue.chains(), queue.chain_bytes()), (3, 8192));
    assert_eq!((queue.slot_head(a), queue.is_issued(b), queue.is_issued(c)), (Some(head_a), true, false));
    assert_eq!((queue.slot_state(a), queue.slot_state(c)), ('I', 'R'));

    // The boot wait gives up: the queue stops while the device holds both.
    queue.stop();
    let writes_at_stop = mem.borrow().bus.driver_writes.len();
    let descriptors_at_stop = queue.free_descriptors();

    // The device, not yet reset, still completes them.
    dev.complete(by_head(&taken, head_b), status::OK, None);
    dev.complete(by_head(&taken, head_a), status::OK, None);
    assert_eq!(queue.drain(&mut dma, |slot, _| panic!("slot {slot} completed after the stop")), Drain::Stopped);
    assert_eq!(queue.device_used_idx(), 2, "the device returned both");
    assert_eq!(queue.last_used(), 0, "the stopped queue read none of them");
    let mut out = vec![0xa5; 4096];
    assert_eq!(queue.finish(&mut dma, b, Some(&mut out)), Err(RequestError::Lost));
    assert_eq!(queue.finish(&mut dma, a, None), Err(RequestError::Lost));
    assert!(out.iter().all(|byte| *byte == 0xa5), "a lost read supplies no bytes");

    // Its memory stays owned: no slot, descriptor or buffer is reused.
    assert_eq!(queue.free_descriptors(), descriptors_at_stop);
    assert_eq!(queue.free_slots(), 0);
    assert_eq!(queue.reserve(7), None);
    assert_eq!(queue.submit(&mut dma, c, request_type::IN, 0, None, 512), Err(SubmitError::Stopped));
    assert!(!queue.publish());
    assert_eq!(mem.borrow().bus.driver_writes.len(), writes_at_stop, "the driver wrote no chain memory");
    assert_eq!(queue.finish(&mut dma, a, None), Err(RequestError::Lost), "still lost");
    assert_eq!(queue.slot_state(a), 'L');
    // A started write's range is released when its chain is returned
    // (block_mmio `release_returned_writes`): a lost chain is not.
    assert!(!queue.is_returned(a) && !queue.is_returned(b) && !queue.is_returned(c));
}

#[test]
fn a_chain_is_returned_from_its_completion_until_it_is_finished() {
    let (_mem, mut dev, mut queue, mut dma) = setup(MODERN);
    let slot = queue.reserve(7).unwrap();
    assert!(!queue.is_returned(slot), "reserved");
    let data = pattern(2, slot, 4096);
    let head = queue.submit(&mut dma, slot, request_type::OUT, 16, Some(&data), 4096).unwrap();
    assert!(!queue.is_returned(slot), "staged");
    queue.publish();
    assert!(!queue.is_returned(slot), "on the device");
    let taken = dev.take();
    dev.complete(by_head(&taken, head), status::OK, None);
    assert!(!queue.is_returned(slot), "used but not drained");
    assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(1));
    assert!(queue.is_returned(slot), "drained");
    assert_eq!(queue.finish(&mut dma, slot, None), Ok(()));
    assert!(!queue.is_returned(slot), "finished: the slot is free");
}

#[test]
fn an_unknown_head_or_an_index_past_the_chains_issued_stops_the_queue() {
    for case in 0..2 {
        let (_mem, mut dev, mut queue, mut dma) = setup(MODERN);
        let a = queue.reserve(7).unwrap();
        let b = queue.reserve(7).unwrap();
        let head_a = queue.submit(&mut dma, a, request_type::IN, 0, None, 512).unwrap();
        let head_b = queue.submit(&mut dma, b, request_type::IN, 8, None, 512).unwrap();
        queue.publish();
        let taken = dev.take();
        dev.complete(by_head(&taken, head_a), status::OK, None);
        if case == 0 {
            // A head no chain of the driver's starts at.
            let stray = (0..SIZE).find(|h| *h != head_a && *h != head_b).unwrap();
            dev.post_raw(u32::from(stray), 513);
        } else {
            // More entries than chains published.
            dev.complete(by_head(&taken, head_b), status::OK, None);
            dev.post_raw(u32::from(head_b), 513);
        }
        let mut drained = Vec::new();
        assert_eq!(queue.drain(&mut dma, |slot, _| drained.push(slot)), Drain::Broken, "case {case}");
        assert!(queue.is_stopped());
        assert_eq!(queue.finish(&mut dma, b, Some(&mut [0; 512])), Err(RequestError::Lost));
        if case == 0 {
            // The entry before the stray one completed normally.
            assert_eq!(drained, [a]);
            let mut out = [0; 512];
            assert_eq!(queue.finish(&mut dma, a, Some(&mut out)), Ok(()));
        } else {
            assert!(drained.is_empty());
            assert_eq!(queue.finish(&mut dma, a, Some(&mut [0; 512])), Err(RequestError::Lost));
        }
        assert_eq!(queue.reserve(7), None);
        assert_eq!(queue.drain(&mut dma, |_, _| panic!("stopped")), Drain::Stopped);
    }
}

#[test]
fn the_negotiated_limits_shape_each_chain() {
    // seg_max 1: one data descriptor per request, even over adjacent frames.
    let one = Limits { seg_max: 1, ..MODERN };
    assert_eq!(one.chain_shape(2), (1, 4096));
    // size_max 2048: each frame takes two descriptors.
    let half = Limits { size_max: 2048, ..MODERN };
    assert_eq!(half.chain_shape(2), (4, 8192));
    assert_eq!(MODERN.chain_shape(MAX_SEGMENTS), (MAX_SEGMENTS, MAX_SEGMENTS * 4096));
    assert_eq!(MODERN.chains_for(128, MAX_SEGMENTS), 7);
    assert_eq!(MODERN.chains_for(256, MAX_SEGMENTS), 14);
    // Queue sizes are powers of two; the legacy layout aligns the used ring.
    assert_eq!((split_queue_size(1024, 256), split_queue_size(200, 256), split_queue_size(0, 256)), (256, 128, 0));
    assert_eq!(split_layout(256, 4096), SplitLayout { avail: 4096, used: 8192, bytes: 8192 + 6 + 8 * 256 });
    assert_eq!(split_layout(128, 4096), SplitLayout { avail: 2048, used: 4096, bytes: 4096 + 6 + 8 * 128 });

    // Three such chains need 18 descriptors; a 16-entry ring takes two.
    let mem = device::shared(SIZE);
    assert!(BlkQueue::new(Ring(mem.clone()), SIZE, half, &storage()).is_err());
    let mut dev = Device::new(&mem, DISK_SECTORS);
    let mut queue = BlkQueue::new(Ring(mem.clone()), SIZE, half, &storage()[..2]).expect("two chains fit");
    let mut dma = Dma(mem.clone());
    assert_eq!(queue.reserve(7), Some(0));
    queue.unreserve(0);
    let slot = queue.reserve(7).unwrap();
    assert_eq!(slot, 0, "an unsubmitted reservation is returned");
    let data = pattern(3, slot, 8192);
    let head = queue.submit(&mut dma, slot, request_type::OUT, 0, Some(&data), 8192).unwrap();
    queue.publish();
    let taken = dev.take();
    let chain = by_head(&taken, head);
    assert_eq!(chain.data.iter().map(|d| (d.addr, d.len)).collect::<Vec<_>>(),
        [(0x10_000, 2048), (0x10_800, 2048), (0x30_000, 2048), (0x30_800, 2048)]);
    assert_eq!(queue.submit(&mut dma, 1, request_type::IN, 0, None, 512), Err(SubmitError::NotReserved));
    drop(mem);
}

/// The place of a request that comes now. The test keeps it to its end.
fn place(start: u64, end: u64, kind: u32) -> Pin<Box<Place<Request>>> {
    Box::pin(Place::new(Request { start, end, kind }))
}

fn read(start: u64, end: u64) -> Pin<Box<Place<Request>>> {
    place(start, end, request_type::IN)
}

fn write(start: u64, end: u64) -> Pin<Box<Place<Request>>> {
    place(start, end, request_type::OUT)
}

fn flush() -> Pin<Box<Place<Request>>> {
    place(0, 0, request_type::FLUSH)
}

#[test]
fn a_flush_waits_for_the_earlier_writes_and_nothing_else_waits_for_it() {
    let mut table: RangeTable<5> = RangeTable::new();
    // One that does not get in leaves the line again.
    fn refused<const N: usize>(table: &mut RangeTable<N>, place: Pin<Box<Place<Request>>>, why: &str) {
        assert_eq!(table.try_admit(place.as_ref()), None, "{why}");
        table.leave_line(&place);
    }
    let first = table.try_admit(write(100, 108).as_ref()).expect("first write");
    refused(&mut table, read(104, 112), "a read of written sectors");
    refused(&mut table, write(107, 108), "an overlapping write");
    let disjoint = table.try_admit(write(108, 116).as_ref()).expect("disjoint write");
    let other = table.try_admit(read(0, 8).as_ref()).expect("disjoint read");
    let shared = table.try_admit(read(4, 12).as_ref()).expect("reads share");
    refused(&mut table, write(0, 4), "a write under reads");
    // The flush waits for the two writes that came before it, not for reads...
    let mine = flush();
    assert_eq!(table.try_admit(mine.as_ref()), None);
    table.release(first);
    assert_eq!(table.try_admit(mine.as_ref()), None);
    // ...nor for a write that comes while it waits.
    let later = table.try_admit(write(200, 208).as_ref()).expect("a write beside a waiting flush");
    table.release(disjoint);
    let out = table.try_admit(mine.as_ref()).expect("flush");
    // While it is out, reads and writes go on, and the next flush waits.
    [other, shared, later].map(|entry| table.release(entry));
    let beside = table.try_admit(write(500, 501).as_ref()).expect("a write beside a flush");
    refused(&mut table, read(0, 501), "a read of written sectors");
    table.release(beside);
    let other = table.try_admit(read(0, 501).as_ref()).expect("a read beside a flush");
    let next = flush();
    assert_eq!(table.try_admit(next.as_ref()), None);
    table.release(out);
    let second = table.try_admit(next.as_ref()).expect("the second flush");
    [second, other].map(|entry| table.release(entry));
    assert!(table.is_empty());
    // A full table makes the next request wait too.
    for start in 0..5 {
        assert!(table.try_admit(read(start * 10, start * 10 + 1).as_ref()).is_some());
    }
    refused(&mut table, read(900, 901), "a sixth read");
    // A flush needs none of its entries.
    assert!(table.try_admit(flush().as_ref()).is_some());
}

/// Flushes go in the order in which they came, whichever tries first after a
/// release, and one that gives up holds up nobody. There is no most that wait.
#[test]
fn a_flush_does_not_go_ahead_of_one_that_waits() {
    let mut table: RangeTable<2> = RangeTable::new();
    let first = table.try_admit(flush().as_ref()).expect("the first flush");
    let waits: Vec<_> = (0..100).map(|_| flush()).collect();
    for flush in waits.iter().rev() {
        assert_eq!(table.try_admit(flush.as_ref()), None);
    }
    table.release(first);
    table.leave_line(&waits[0]);
    for (index, flush) in waits.iter().enumerate().skip(1) {
        for later in &waits[index + 1..] {
            assert_eq!(table.try_admit(later.as_ref()), None, "a later flush, before {index}");
        }
        let entry = table.try_admit(flush.as_ref()).expect("the oldest flush");
        table.release(entry);
    }
    assert!(table.is_empty());
}

/// A commit's write that finds the table full gets the next entry, though
/// readers that come later try first, each time. And a write of sectors that
/// others read is not held up by those who come to read them after it.
#[test]
fn a_request_that_waits_for_the_table_goes_before_those_that_came_later() {
    let mut table: RangeTable<2> = RangeTable::new();
    let held = [0, 10].map(|at| table.try_admit(read(at, at + 8).as_ref()).unwrap());
    let commit = write(100, 108);
    assert_eq!(table.try_admit(commit.as_ref()), None, "the table is full");
    table.release(held[0]);
    let late = read(200, 208);
    assert_eq!(table.try_admit(late.as_ref()), None, "a later read takes the entry of a write that waits");
    let entry = table.try_admit(commit.as_ref()).expect("the write");
    assert_eq!(table.try_admit(late.as_ref()), None, "the table is full again");
    table.release(entry);
    let entry = table.try_admit(late.as_ref()).expect("the read");
    table.release(entry);

    let over = write(12, 14);
    assert_eq!(table.try_admit(over.as_ref()), None, "a write under a read");
    let late = read(12, 14);
    assert_eq!(table.try_admit(late.as_ref()), None, "a later read goes ahead of a write that waits");
    table.release(held[1]);
    assert_eq!(table.try_admit(late.as_ref()), None);
    let entry = table.try_admit(over.as_ref()).expect("the write");
    table.release(entry);
    let entry = table.try_admit(late.as_ref()).expect("the read");
    table.release(entry);
    assert!(table.is_empty());
}

/// The chain slot that gets free is for the one that waits longest, whoever asks
/// first: a request that came later takes only another one.
#[test]
fn a_chain_slot_goes_to_the_one_that_waits_longest() {
    let (_mem, _device, mut queue, _dma) = setup(MODERN);
    let chains = queue.chains();
    let (earlier, middle, later) = (read(0, 1), flush(), [read(0, 1), write(0, 1)]);
    let held: Vec<usize> = (0..chains).map(|_| queue.reserve(7).unwrap()).collect();
    for waits in [&later[0], &middle, &earlier, &later[1]] {
        assert_eq!(queue.reserve_in_turn(1, waits.as_ref(), true), None);
    }
    // One slot: the earlier read's.
    queue.unreserve(held[0]);
    for refused in [&later[0], &later[1], &middle] {
        assert_eq!(queue.reserve_in_turn(1, refused.as_ref(), true), None, "{:?}", refused.asks);
    }
    assert_eq!(queue.reserve_in_turn(1, earlier.as_ref(), true), Some(held[0]));
    // One more: the flush's. A second one is the later read's, and not the
    // write's that came after it.
    queue.unreserve(held[1]);
    for refused in &later {
        assert_eq!(queue.reserve_in_turn(1, refused.as_ref(), true), None, "{:?}", refused.asks);
        assert!(!queue.may_reserve(refused));
    }
    queue.unreserve(held[2]);
    assert_eq!(queue.reserve_in_turn(1, later[1].as_ref(), true), None, "a write takes the slot of a read before it");
    assert!(queue.reserve_in_turn(1, later[0].as_ref(), true).is_some(), "the flush holds up more than one slot");
    assert!(queue.reserve_in_turn(1, middle.as_ref(), true).is_some());
    // One that gives up keeps no slot.
    let next = flush();
    queue.unreserve(held[1]);
    let last = write(0, 1);
    assert_eq!(queue.reserve_in_turn(1, last.as_ref(), true), None);
    assert!(queue.reserve_in_turn(1, later[1].as_ref(), true).is_some());
    assert_eq!(queue.reserve_in_turn(1, next.as_ref(), true), None);
    queue.unreserve(held[0]);
    assert_eq!(queue.reserve_in_turn(1, last.as_ref(), true), None);
    queue.leave_line(&next);
    assert!(queue.reserve_in_turn(1, last.as_ref(), true).is_some());
    // Nobody waits for a slot of a queue that stopped.
    let lost = read(0, 1);
    assert_eq!(queue.reserve_in_turn(1, lost.as_ref(), true), None);
    queue.stop();
    assert!(!lost.waits());
}

#[test]
fn a_slot_reports_the_tag_of_the_owner_whose_chain_completed() {
    // Owner P's chain completes on slot 0 and P takes its result. Owner X
    // reserves slot 0 next. The drain of X's chain must report X's tag: the
    // tag goes with the slot's ownership, so P, after `finish`, holds no
    // handle on what X armed.
    let (_mem, mut dev, mut queue, mut dma) = setup(MODERN);
    let p = queue.reserve(0x1111).unwrap();
    assert_eq!((p, queue.tag(p)), (0, 0x1111));
    let head = queue.submit(&mut dma, p, request_type::IN, 0, None, 512).unwrap();
    queue.publish();
    let taken = dev.take();
    dev.complete(by_head(&taken, head), status::OK, None);
    let mut drained = Vec::new();
    assert_eq!(queue.drain(&mut dma, |slot, tag| drained.push((slot, tag))), Drain::Completed(1));
    assert_eq!(drained, [(0, 0x1111)]);
    assert_eq!(queue.finish(&mut dma, p, Some(&mut [0; 512])), Ok(()));
    assert_eq!(queue.tag(p), 0, "taking the result ends the owner's tag");

    let x = queue.reserve(0x2222).unwrap();
    assert_eq!((x, queue.tag(x)), (0, 0x2222), "the next owner reuses slot 0");
    let head = queue.submit(&mut dma, x, request_type::IN, 8, None, 512).unwrap();
    queue.publish();
    let taken = dev.take();
    dev.complete(by_head(&taken, head), status::OK, None);
    drained.clear();
    assert_eq!(queue.drain(&mut dma, |slot, tag| drained.push((slot, tag))), Drain::Completed(1));
    assert_eq!(drained, [(0, 0x2222)], "the drain wakes the owner that armed the slot");

    // An unsubmitted reservation gives its tag back with the slot.
    assert_eq!(queue.finish(&mut dma, x, Some(&mut [0; 512])), Ok(()));
    let r = queue.reserve(0x3333).unwrap();
    queue.unreserve(r);
    assert_eq!(queue.tag(r), 0);
    // A lost chain keeps its tag, so a stop can still wake its owner.
    let l = queue.reserve(0x4444).unwrap();
    queue.submit(&mut dma, l, request_type::IN, 0, None, 512).unwrap();
    queue.publish();
    queue.stop();
    assert_eq!(queue.tag(l), 0x4444);
}

#[test]
fn a_used_entry_naming_a_staged_chain_stops_the_queue_and_keeps_the_chain() {
    // Chain A is published; chain B is built and its available entry
    // written, but `avail.idx` does not cover it yet. A device that returns
    // B's head has named a chain it was not yet given (section 2.7.8): the
    // driver must not complete B, wake its owner or recycle its
    // descriptors while the staged entry still points at them.
    let (mem, mut dev, mut queue, mut dma) = setup(MODERN);
    let a = queue.reserve(0xa).unwrap();
    let b = queue.reserve(0xb).unwrap();
    let head_a = queue.submit(&mut dma, a, request_type::IN, 0, None, 512).unwrap();
    queue.publish();
    let taken = dev.take();
    let head_b = queue.submit(&mut dma, b, request_type::OUT, 8, Some(&[0x5a; 512]), 512).unwrap();
    let descriptors_staged = queue.free_descriptors();
    dev.post_raw(u32::from(head_b), 1);
    let mut drained = Vec::new();
    assert_eq!(queue.drain(&mut dma, |slot, tag| drained.push((slot, tag))), Drain::Broken);
    assert!(drained.is_empty(), "the staged chain's owner was woken as if it completed");
    assert_eq!(queue.free_descriptors(), descriptors_staged, "the staged chain's descriptors were recycled");
    assert_eq!(queue.finish(&mut dma, b, None), Err(RequestError::Lost));
    assert!(!queue.publish(), "the stopped queue published the staged chain");
    assert_eq!(mem.borrow().avail_idx, 1);
    // The published chain the device really holds is lost with it.
    dev.complete(by_head(&taken, head_a), status::OK, None);
    assert_eq!(queue.finish(&mut dma, a, Some(&mut [0; 512])), Err(RequestError::Lost));
}

#[test]
fn a_stopped_queue_publishes_no_staged_chain() {
    // Caller W stages a write; before W publishes, another caller's wait is
    // abandoned and the queue stops, so W's chain is lost and W gets an
    // error. The device must then not be given that write.
    let (mem, mut dev, mut queue, mut dma) = setup(MODERN);
    let w = queue.reserve(0x77).unwrap();
    queue.submit(&mut dma, w, request_type::OUT, 16, Some(&[0xc3; 1024]), 1024).unwrap();
    queue.stop();
    assert_eq!(queue.finish(&mut dma, w, None), Err(RequestError::Lost));
    assert!(!queue.publish(), "publish reported a notification for a stopped queue");
    assert!(mem.borrow().idx_stores.is_empty(), "the stopped queue stored avail.idx");
    assert!(dev.take().is_empty(), "the device was given a write its caller saw fail");
}

#[test]
fn a_small_ring_gets_a_shorter_chain_instead_of_no_device() {
    // Budget: 512 KiB of frames, as both drivers give a device.
    const BUDGET_FRAMES: usize = 128;
    // A 16-frame chain needs 18 descriptors, so a 16-entry ring fits 0 of
    // them: attach used to refuse the device on exactly this count.
    assert_eq!(MODERN.chains_for(16, MAX_SEGMENTS), 0);
    // The plan shortens the chain until one fits, and adds no frame that
    // could carry no data.
    assert_eq!(MODERN.chain_plan(16, MAX_SEGMENTS, BUDGET_FRAMES), Some((1, 14)));
    assert_eq!(MODERN.chain_plan(4, MAX_SEGMENTS, BUDGET_FRAMES), Some((1, 2)));
    assert_eq!(Limits { size_max: 2048, ..MODERN }.chain_plan(16, MAX_SEGMENTS, BUDGET_FRAMES), Some((1, 7)));
    assert_eq!(Limits { seg_max: 1, ..MODERN }.chain_plan(16, MAX_SEGMENTS, BUDGET_FRAMES), Some((5, 1)));
    // A large ring keeps 8 chains of 64 KiB.
    assert_eq!(MODERN.chain_plan(256, MAX_SEGMENTS, BUDGET_FRAMES), Some((8, MAX_SEGMENTS)));
    // Header, one data descriptor and status: a 2-entry ring fits no chain.
    assert_eq!(MODERN.chain_plan(2, MAX_SEGMENTS, BUDGET_FRAMES), None);

    // The planned chain runs a full-length write and read on the 16-entry ring.
    let (chains, frames) = MODERN.chain_plan(SIZE, MAX_SEGMENTS, BUDGET_FRAMES).unwrap();
    let mut chain = ChainStorage::EMPTY;
    chain.header = 0x1000;
    chain.status = 0x2000;
    for (index, frame) in chain.frames[..frames].iter_mut().enumerate() {
        *frame = 0x100_000 + 0x2000 * index as u64;
    }
    chain.frame_count = frames;
    let mem = device::shared(SIZE);
    let mut dev = Device::new(&mem, DISK_SECTORS);
    let mut queue = BlkQueue::new(Ring(mem.clone()), SIZE, MODERN, &vec![chain; chains]).expect("the planned chain fits");
    let mut dma = Dma(mem.clone());
    let len = queue.chain_bytes();
    assert_eq!(len, 14 * 4096);
    let data = pattern(9, 0, len);
    let slot = queue.reserve(1).unwrap();
    let head = queue.submit(&mut dma, slot, request_type::OUT, 0, Some(&data), len).unwrap();
    queue.publish();
    let taken = dev.take();
    dev.complete(by_head(&taken, head), status::OK, None);
    assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(1));
    assert_eq!(queue.finish(&mut dma, slot, None), Ok(()));
    assert_eq!(queue.free_descriptors(), SIZE);
    assert_eq!(&dev.disk[..len], &data[..]);
}

#[test]
fn pooled_frames_stay_with_each_attempt_through_retirement_or_stop() {
    let mem = device::shared(SIZE);
    let mut dev = Device::new(&mem, DISK_SECTORS);
    let mut dma = Dma(mem.clone());
    let storage: Vec<_> = (0..4).map(|slot| {
        let mut chain = ChainStorage::EMPTY;
        chain.header = 0x1000 + 16 * slot as u64;
        chain.status = 0x2000 + 16 * slot as u64;
        let base = 0x10_000 + 0x4_000 * slot as u64;
        chain.frames[..3].copy_from_slice(&[base, base + 4096, base + 8192]);
        chain.frame_count = 3;
        chain
    }).collect();
    let mut queue = BlkQueue::new(Ring(mem.clone()), SIZE, MODERN, &storage)
        .expect("four contiguous three-frame slots need twelve descriptors");
    let source = pattern(3, 0, 3 * 4096);
    let slots: Vec<_> = (1..=4).map(|tag| {
        let slot = queue.reserve(tag).unwrap();
        queue.submit(&mut dma, slot, request_type::OUT, 32 * tag as u64,
            Some(&source), source.len()).unwrap();
        slot
    }).collect();
    assert!(queue.publish());
    let taken = dev.take();
    assert_eq!(taken.len(), 4);
    assert_eq!(queue.reserve(5), None);
    assert_eq!(queue.finish(&mut dma, slots[0], None), Err(RequestError::Pending));

    dev.complete(&taken[1], status::IOERR, None);
    assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(1));
    assert_eq!(queue.finish(&mut dma, slots[1], None), Err(RequestError::Media));
    let retry = queue.reserve(5).unwrap();
    assert_eq!(retry, slots[1]);
    let replacement = pattern(4, 1, source.len());
    queue.submit(&mut dma, retry, request_type::OUT, taken[1].sector,
        Some(&replacement), replacement.len()).unwrap();
    assert!(queue.publish());
    let attempt = dev.take().pop().unwrap();
    assert_eq!(attempt.data[0].addr, taken[1].data[0].addr);
    for chain in [&taken[0], &taken[2], &taken[3]] {
        let mut observed = vec![0; source.len()];
        mem.borrow().bus.load(chain.data[0].addr, &mut observed);
        assert_eq!(observed, source);
    }

    queue.stop();
    dev.complete(&attempt, status::OK, None);
    assert_eq!(queue.drain(&mut dma, |_, _| panic!("stopped queue retired a chain")), Drain::Stopped);
    for slot in slots {
        assert_eq!(queue.finish(&mut dma, slot, None), Err(RequestError::Lost));
    }
    assert_eq!(queue.reserve(6), None, "unaccounted frames need a reset");
    let start = attempt.sector as usize * 512;
    assert_eq!(&dev.disk[start..start + replacement.len()], &replacement);
}

#[test]
fn pooled_writes_split_at_segment_and_size_limits() {
    let mem = device::shared(SIZE);
    let mut dev = Device::new(&mem, DISK_SECTORS);
    let mut dma = Dma(mem.clone());
    let mut storage = storage()[1]; // two physically adjacent pages
    storage.frames[2] = storage.frames[1] + 4096;
    storage.frame_count = 3;
    let limits = Limits { seg_max: 3, size_max: 3584, exact_used_len: true };
    let mut queue = BlkQueue::new(Ring(mem), SIZE, limits, &[storage]).unwrap();
    // Three 3.5 KiB segments fit, even across physical frame boundaries.
    let source = pattern(8, 7, 23 * 512);
    let mut sector = 17;
    let mut writes = Vec::new();
    for bytes in source.chunks(queue.chain_bytes()) {
        let slot = queue.reserve(1).unwrap();
        queue.submit(&mut dma, slot, request_type::OUT, sector, Some(bytes), bytes.len()).unwrap();
        assert!(queue.publish());
        let chain = dev.take().pop().unwrap();
        writes.push((chain.sector, chain.data.iter().map(|desc| desc.len).collect::<Vec<_>>()));
        dev.complete(&chain, status::OK, None);
        assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(1));
        assert_eq!(queue.finish(&mut dma, slot, None), Ok(()));
        sector += (bytes.len() / 512) as u64;
    }
    assert_eq!(writes, [(17, vec![3584, 3584, 3584]), (38, vec![1024])]);
    assert_eq!(&dev.disk[17 * 512..40 * 512], &source);
    assert_eq!(dev.disk[17 * 512 - 1], 0);
    assert_eq!(dev.disk[40 * 512], 0);
}

#[test]
fn pooled_write_uses_planned_contiguous_storage() {
    let budget = 2 * 1024 * 1024;
    assert_eq!(MODERN.pool_plan(256, budget), Some((16, 128 * 1024)));
    assert_eq!(MODERN.pool_plan(2, budget), None);
    assert_eq!(MODERN.pool_plan(256, FRAME_BYTES - 1), None);
    assert_eq!(MODERN.pool_plan(256, FRAME_BYTES), Some((1, FRAME_BYTES)));

    let limits = Limits { seg_max: 3, size_max: 3584, ..MODERN };
    // Two slots each get two data descriptors after the header and status.
    let (chains, bytes) = limits.pool_plan(8, budget).unwrap();
    assert_eq!((chains, bytes), (2, 7168));
    assert_eq!(limits.pool_plan(16, budget), Some((5, 3584)));
    assert_eq!(limits.pool_plan(256, budget), Some((16, 10_752)));
    assert_eq!(Limits { size_max: 256, ..limits }.pool_plan(8, budget), None);

    let mem = device::shared(8);
    let mut dev = Device::new(&mem, DISK_SECTORS);
    let mut dma = Dma(mem.clone());
    let storage = [
        ChainStorage::contiguous(0x1000, 0x2000, 0x10_000, bytes),
        ChainStorage::contiguous(0x1010, 0x2010, 0x12_000, bytes),
    ];
    let mut queue = BlkQueue::new(Ring(mem.clone()), 8, limits, &storage).unwrap();
    assert_eq!(queue.chain_bytes(), bytes);
    for (index, base) in [0x10_000, 0x12_000].into_iter().enumerate() {
        let slot = queue.reserve(index as u32 + 1).unwrap();
        let addr = queue.reserved_write_buffer(slot, bytes).unwrap();
        assert_eq!(addr, base);
        dma.write_bytes(addr, &pattern(5, index, bytes));
        queue.submit_copied_write(&mut dma, slot, 32 * index as u64, bytes).unwrap();
    }
    assert_eq!(queue.free_descriptors(), 0);
    assert!(queue.publish());
    let taken = dev.take();
    assert_eq!(taken.len(), chains);
    for (index, chain) in taken.iter().enumerate() {
        let base = [0x10_000, 0x12_000][index];
        let segments: Vec<_> = chain.data.iter().map(|desc| (desc.addr, desc.len)).collect();
        assert_eq!(segments, [(base, 3584), (base + 3584, 3584)]);
        dev.complete(chain, status::OK, None);
        let start = index * 32 * 512;
        assert_eq!(&dev.disk[start..start + bytes], &pattern(5, index, bytes));
    }
    assert_eq!(queue.drain(&mut dma, |_, _| {}), Drain::Completed(chains));
    for slot in 0..chains {
        assert_eq!(queue.finish(&mut dma, slot, None), Ok(()));
    }
    assert_eq!(queue.free_descriptors(), 8);
}
