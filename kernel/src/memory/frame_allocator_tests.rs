//! The frame-custody gate over the buddy allocator, its zones and per-CPU
//! page caches (E1-8). Each case tests the property the gate tested over
//! the frontier and its LIFO list, in the new structure: a return is
//! recorded on exactly one free list, a copied lease is stale once its frame
//! is reused, untracked and never-allocated returns are told apart, a live
//! frame put on a free list is refused rather than handed out, and a block
//! lease returns whole or splits into frames.
use super::*;
use crate::test_framework::registry::TestResult;
use crate::memory::frame_meta::{BUDDY_HEAD, PCP_CACHED, ST_NEVER};

/// The frames free now: on the zones' lists and in the page caches.
pub fn free_list_len_for_gate() -> usize {
    memory_stats().free_frames
}

/// The free frames as the gate counts them (DEV-244(3)).
///
/// x86 runs the gate from `memory::init`, before the scheduler and the other
/// CPUs start, so the global free count moves only with the gate's own
/// claims and returns. ARM64 runs it as a boot-test thread with the other
/// CPUs live, and their frame traffic (slab pages, kernel stacks) moves the
/// global count between two reads. There the count is the gate's own: a
/// frame tally (`frame_tally`) armed for the gate's thread, read as the
/// frames it gave back (its own claims returned, and frames it returned that
/// it did not claim) less the frames it claimed. A return the allocator
/// accepts adds 1 and a refused return adds 0, as on the free lists.
struct GateFrames {
    #[cfg(target_arch = "aarch64")]
    tally: crate::memory::frame_tally::FrameTally,
}

impl GateFrames {
    fn arm() -> Result<GateFrames, &'static str> {
        Ok(GateFrames {
            #[cfg(target_arch = "aarch64")]
            tally: crate::memory::frame_tally::FrameTally::arm()?,
        })
    }

    fn free(&self) -> i64 {
        #[cfg(target_arch = "aarch64")]
        {
            let reading = self.tally.reading();
            let gave: u64 = reading.returned.iter().sum::<u64>() + reading.foreign.iter().sum::<u64>();
            let took: u64 = reading.taken.iter().sum();
            gave as i64 - took as i64
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            free_list_len_for_gate() as i64
        }
    }

    /// An overflowed tally missed claims, so its counts cannot judge a step.
    fn exact(&self) -> bool {
        #[cfg(target_arch = "aarch64")]
        return !self.tally.reading().overflowed;
        #[cfg(not(target_arch = "aarch64"))]
        return true;
    }
}

/// How many free lists hold `frame`: its page-cache flag, plus a free block
/// of its zone that covers it. A frame correctly returned is on exactly one.
fn lists_holding(frame: PhysFrame) -> u8 {
    let (Some(meta), pfn) = (frame_meta(), pfn(frame)) else {
        return 0;
    };
    let Some(entry) = meta.entry(pfn) else {
        return 0;
    };
    let cached = entry.flags() & PCP_CACHED != 0;
    let in_block =
        KernelZones.with(entry.zone() as usize, true, |z| z.buddy.holds(meta, pfn)).unwrap_or(false);
    u8::from(cached) + u8::from(in_block)
}

/// Whether `frame`, returned at `generation`, is free on exactly one list,
/// or was claimed again since (its generation moved on): another CPU may
/// take a frame from the shared buddy as soon as it is listed, and a claim
/// takes only a listed frame.
fn listed_once(frame: PhysFrame, generation: u32) -> bool {
    lists_holding(frame) == 1
        || frame_state(frame).is_some_and(|(_, current)| current != generation)
}

/// Move each published page cache's frames to the buddy, then take `frame` out of
/// the free block that holds it, still free in its state word.
fn take_free_frame(frame: PhysFrame) -> bool {
    let Some(meta) = frame_meta() else {
        return false;
    };
    crate::arch_without_interrupts(|| {
        page_cache_cpu::drain_cpus(meta, &KernelZones, &KernelCaches, crate::memory::kmem::named_cpu(), Ctx::Normal)
    });
    let pfn = pfn(frame);
    let zone = meta.entry(pfn).map_or(DMA32, |entry| entry.zone() as usize);
    KernelZones.with(zone, true, |z| z.buddy.take_frame(meta, pfn)).unwrap_or(false)
}

/// The first frame above the highest usable range. This forces the
/// production lookup to reject the address rather than index past the
/// metadata.
fn above_top_of_ram_frame() -> Option<PhysFrame> {
    let info = MEMORY_INFO.get()?;
    let top = info.iter()
        .map(|region| region.end)
        .max()?;
    let aligned = top.checked_add(0xfff)? & !0xfff;
    Some(PhysFrame::containing_address(PhysAddr::new(aligned)))
}

/// Take a seeded frame that no allocation has handed out out of the buddy
/// without claiming it. It stays never-issued and on no list for the rest of
/// the boot, so exercising the production deallocation wrapper cannot race
/// a live owner.
fn reserve_never_allocated_frame() -> Option<PhysFrame> {
    let meta = frame_meta()?;
    let mut found = None;
    meta.for_each(|pfn, entry| {
        if found.is_none() && pfn * 4096 >= LOW_MEMORY_FLOOR && entry.state() == ST_NEVER && entry.flags() & (BUDDY_HEAD | PCP_CACHED) == BUDDY_HEAD {
            found = Some(pfn);
        }
    });
    let frame = frame_at(found?);
    take_free_frame(frame).then_some(frame)
}

fn stale_lease_fixture() -> Option<(FrameLease, FrameLease)> {
    let stale = allocate_frame_leased()?;
    if return_lease(stale) != ReturnOutcome::Returned {
        return None;
    }
    if !take_free_frame(stale.frame) {
        return None;
    }
    let generation = frame_meta()?.claim(pfn(stale.frame), 0, 0).ok()?;
    let current = FrameLease { frame: stale.frame, generation };
    if current.generation == stale.generation {
        return None;
    }
    Some((stale, current))
}

fn counters() -> [u64; 5] {
    use crate::tracing::providers::teardown;
    [
        teardown::FRAME_RETURN_REFUSED_DOUBLE.aggregate(),
        teardown::FRAME_RETURN_REFUSED_STALE.aggregate(),
        teardown::FRAME_RETURN_REFUSED_NEVER_ALLOCATED.aggregate(),
        teardown::FRAME_RETURN_REFUSED_UNTRACKED.aggregate(),
        teardown::FRAME_DUPLICATE_ALLOC_REFUSED.aggregate(),
    ]
}

fn healthy_round_trip() -> bool {
    let before = counters();
    let Some(lease) = allocate_frame_leased() else {
        return false;
    };
    return_lease(lease) == ReturnOutcome::Returned && counters() == before
}

fn frame_state(frame: PhysFrame) -> Option<(u32, u32)> {
    let entry = frame_meta()?.entry(pfn(frame))?;
    Some((entry.state(), entry.generation()))
}

/// Put three live frames at the head of this CPU's page-cache list that the
/// next allocation pops, as a corrupt return would, and allocate once on
/// the same CPU: the allocation must refuse each and return a distinct
/// frame. An empty result means this CPU has no published cache.
fn allocate_past_live_candidates(frames: &[PhysFrame; 3]) -> Option<Option<FrameLease>> {
    let meta = frame_meta()?;
    let zone = if KernelZones.exists(NORMAL) { NORMAL } else { DMA32 };
    crate::arch_without_interrupts(|| {
        let cpu = crate::memory::kmem::named_cpu()?;
        KernelCaches.with(cpu, true, |cache| {
            for &frame in frames {
                cache.put(meta, zone, Mobility::Unmovable, pfn(frame));
            }
        })?;
        Some(allocate_frame_leased())
    })
}

pub fn frame_custody_refusal_gate_test() -> TestResult {
    let start = counters();
    if start != [0; 5] {
        return TestResult::Fail("A-D: unexpected refusal preceded injection gate");
    }
    let gate = match GateFrames::arm() {
        Ok(gate) => gate,
        Err(reason) => return TestResult::Fail(reason),
    };

    // A: one committed return followed by one refused double return.
    let lease = match allocate_frame_leased() {
        Some(lease) => lease,
        None => return TestResult::Fail("A: lease allocation failed"),
    };
    let free_before = gate.free();
    if return_lease(lease) != ReturnOutcome::Returned
        || return_lease(lease) != ReturnOutcome::RefusedDoubleRelease
        || gate.free() != free_before + 1
        || !listed_once(lease.frame, lease.generation)
        || !healthy_round_trip()
    {
        return TestResult::Fail("A: double return or recovery was not exact");
    }

    // B: reuse the exact frame and prove the copied old lease is stale.
    let (stale, current) = match stale_lease_fixture() {
        Some(fixture) => fixture,
        None => return TestResult::Fail("B: exact frame reuse failed"),
    };
    if return_lease(stale) != ReturnOutcome::RefusedStale {
        return TestResult::Fail("B: stale lease was not refused");
    }
    if frame_state(current.frame) != Some((ST_ALLOCATED, current.generation)) {
        return TestResult::Fail("B: stale return changed the current owner");
    }
    if return_lease(current) != ReturnOutcome::Returned || !healthy_round_trip() {
        return TestResult::Fail("B: healthy return failed after stale refusal");
    }

    // C: out-of-region and in-region-never-issued frames are distinct.
    let untracked = match above_top_of_ram_frame() {
        Some(frame) => frame,
        None => return TestResult::Fail("C: above-RAM frame fixture unavailable"),
    };
    let free_before = gate.free();
    let before_untracked = counters();
    deallocate_frame(untracked);
    let after_untracked = counters();
    if after_untracked[3] != before_untracked[3] + 1 || gate.free() != free_before {
        return TestResult::Fail("C: untracked frame return was not isolated");
    }
    let never_frame = match reserve_never_allocated_frame() {
        Some(frame) => frame,
        None => return TestResult::Fail("C: no never-allocated frame available"),
    };
    let free_before = gate.free();
    let before_never = counters();
    deallocate_frame(never_frame);
    if counters()[2] != before_never[2] + 1
        || gate.free() != free_before
        || lists_holding(never_frame) != 0
        || !healthy_round_trip()
    {
        return TestResult::Fail("C: refusal taxonomy or recovery was not exact");
    }

    // D: three live frames put on a free list are each withheld before
    // escaping, and the allocation still succeeds with a distinct frame.
    let mut live = [None; 3];
    for slot in live.iter_mut() {
        *slot = allocate_frame_leased();
    }
    let [Some(first), Some(second), Some(third)] = live else {
        for lease in live.into_iter().flatten() {
            let _ = return_lease(lease);
        }
        return TestResult::Fail("D: live lease allocation failed");
    };
    let live = [first, second, third];
    let frames = live.map(FrameLease::frame);
    let live_before = frames.map(frame_state);
    let duplicate_before = counters()[4];
    let Some(replacement) = allocate_past_live_candidates(&frames) else {
        live.into_iter().for_each(|lease| { let _ = return_lease(lease); });
        return TestResult::Fail("D: duplicate fixture injection failed");
    };
    let still_listed = frames.iter().any(|&frame| frame_entry(frame).is_some_and(|entry| entry.flags() & PCP_CACHED != 0));
    let live_after = frames.map(frame_state);
    let replacement_is_distinct = replacement
        .as_ref()
        .is_some_and(|replacement| !frames.contains(&replacement.frame));
    let replacement_missing = replacement.is_none();
    let replacement_returned =
        replacement.is_none_or(|lease| return_lease(lease) == ReturnOutcome::Returned);
    let live_returned = !still_listed
        && live.into_iter().all(|lease| return_lease(lease) == ReturnOutcome::Returned);
    if !replacement_returned || !live_returned {
        return TestResult::Fail("D: failure cleanup could not restore frame owners");
    }
    if live_before.contains(&None)
        || live_after != live_before
        || !replacement_is_distinct
        || counters()[4] != duplicate_before + 3
    {
        if replacement_missing {
            return TestResult::Fail("D: duplicates were reported as OOM");
        }
        return TestResult::Fail("D: duplicate live frame escaped allocation");
    }
    if !healthy_round_trip() {
        return TestResult::Fail("D: healthy allocation failed after duplicate refusal");
    }

    // E: a block lease returns whole, or splits into frames that return one
    // at a time, with no refusal.
    let free_before = gate.free();
    let whole = match alloc_pages(2, Want::Any, Ctx::Normal) {
        Ok(lease) => lease,
        Err(_) => return TestResult::Fail("E: block allocation failed"),
    };
    let block: [(PhysFrame, u32); 4] = core::array::from_fn(|index| {
        let frame = frame_at(whole.pfn() + index as u64);
        (frame, frame_state(frame).map_or(0, |(_, generation)| generation))
    });
    if return_block(whole) != ReturnOutcome::Returned
        || gate.free() != free_before
        || !block.iter().all(|&(frame, generation)| listed_once(frame, generation))
    {
        return TestResult::Fail("E: block return was not exact");
    }
    let split = match alloc_pages(2, Want::Any, Ctx::Normal) {
        Ok(lease) => lease,
        Err(_) => return TestResult::Fail("E: block allocation failed"),
    };
    let mut frames = [None; 4];
    let mut index = 0;
    let outcome = split_block(split, |lease| {
        if index < frames.len() {
            frames[index] = Some(lease);
        }
        index += 1;
    });
    let returned = frames.into_iter().flatten().filter(|&lease| return_lease(lease) == ReturnOutcome::Returned).count();
    if outcome != ReturnOutcome::Returned
        || index != 4
        || returned != 4
        || gate.free() != free_before
        || !frames.into_iter().flatten().all(|lease| listed_once(lease.frame, lease.generation))
    {
        return TestResult::Fail("E: split block frames did not return one at a time");
    }
    if !gate.exact() {
        return TestResult::Fail("A-E: the gate's frame tally overflowed");
    }

    let end = counters();
    if end[0] != start[0] + 1
        || end[1] != start[1] + 1
        || end[2] != start[2] + 1
        || end[3] != start[3] + 1
        || end[4] != start[4] + 3
    {
        return TestResult::Fail("A-E: refusal counter deltas were not exact");
    }
    TestResult::Pass
}

pub fn frame_custody_healthy_counters_test() -> TestResult {
    if counters() != [1, 1, 1, 1, 3] {
        return TestResult::Fail("late guard read found an unexpected production refusal");
    }
    TestResult::Pass
}

#[cfg(target_arch = "x86_64")]
pub fn run_x86_frame_custody_gate() {
    crate::serial_println!("[TEST:process:frame_custody_refusal_gate:START]");
    let result = frame_custody_refusal_gate_test();
    if result.is_pass() {
        crate::serial_println!("[TEST:process:frame_custody_refusal_gate:PASS]");
    } else {
        crate::serial_println!(
            "[TEST:process:frame_custody_refusal_gate:FAIL:{:?}]",
            result
        );
    }
    let values = counters();
    crate::serial_println!(
        "[FRAME_CUSTODY_COUNTERS:x86:double={}:stale={}:never={}:untracked={}:duplicate={}]",
        values[0], values[1], values[2], values[3], values[4]
    );
    assert!(result.is_pass(), "x86 frame custody refusal gate failed");
}
