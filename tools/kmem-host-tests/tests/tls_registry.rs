//! #3703: x86's TLS table was a vector indexed by thread ID. IDs only count
//! up, so it grew with the threads the boot created and kept a slot for
//! each one that had exited; on the R240 the threads suite doubled it inside
//! its memory reading. These drive the kernel's `tls/registry.rs` the way
//! thread creation and x86's reclaim do.
extern crate alloc;

#[path = "../../../kernel/src/tls/registry.rs"]
mod registry;

use registry::Registry;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static REFUSE: Cell<bool> = const { Cell::new(false) };
    /// Bytes this thread has allocated and not freed.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if REFUSE.try_with(Cell::get).unwrap_or(false) {
            return std::ptr::null_mut();
        }
        let _ = LIVE.try_with(|live| live.set(live.get() + layout.size() as isize));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = LIVE.try_with(|live| live.set(live.get() - layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn block(thread_id: u64) -> u64 {
    0x10000 + thread_id * 0x1000
}

/// 20,000 threads created and reclaimed in waves of 256, as the threads
/// suite does: the table's heap stays the size of one wave, not of the
/// highest thread ID.
#[test]
fn the_table_holds_the_live_threads_not_every_id_issued() {
    let held = LIVE.with(Cell::get);
    let mut table = Registry::new();
    table.register(0, 0xffff_c900_4000_0000).unwrap();
    let mut peak = 0;
    for wave in 0..20_000u64 / 256 {
        let ids = (1 + wave * 256)..(1 + (wave + 1) * 256);
        for id in ids.clone() {
            table.register(id, block(id)).unwrap();
        }
        peak = peak.max(LIVE.with(Cell::get) - held);
        table.forget(ids);
    }
    let after = LIVE.with(Cell::get) - held;
    assert!(peak <= 2 * 257 * 16, "one wave of 257 entries took {peak} bytes");
    assert_eq!(after, peak, "the table grew after its first wave: {after} bytes for 257 live threads");
    assert_eq!(table.get(0), Some(0xffff_c900_4000_0000));
    assert_eq!(table.get(19_000), None);
}

/// Fork reserves the child's entry before publishing it and registers after
/// (E1-13): the registration does not allocate, even when other threads
/// registered in between.
#[test]
fn a_reserved_registration_does_not_allocate() {
    let mut table = Registry::new();
    table.try_reserve_thread(500).unwrap();
    assert_eq!(table.get(500), Some(0), "reserved, no block yet");
    for id in 501..600 {
        table.register(id, block(id)).unwrap();
    }
    REFUSE.set(true);
    let registered = table.register(500, block(500)).is_ok();
    REFUSE.set(false);
    assert!(registered, "the reserved registration needed the heap");
    assert_eq!(table.get(500), Some(block(500)));
}

/// A failed x86 fork is never dispatched or reclaimed by the scheduler.
/// Its reservation has to be dropped on any preparation error.
#[test]
fn an_unpublished_fork_releases_its_tls_reservation() {
    let manager = include_str!("../../../kernel/src/process/manager.rs");
    let fork = manager.split("fn complete_fork(").nth(1).expect("x86 fork");
    let fork = fork.split("\n    }").next().unwrap();
    let reserve = fork
        .find("let tls_reservation = crate::tls::reserve_thread_tls(child_thread_id)?;")
        .expect("x86 fork owns the reservation during fallible preparation");
    let publish = fork.find("self.processes.insert(row, child_pid, child_process);").unwrap();
    let commit = fork.find("tls_reservation.publish();").expect("published fork keeps its slot");
    assert!(reserve < publish && publish < commit);

    let tls = include_str!("../../../kernel/src/tls.rs");
    let cleanup = tls.split("impl Drop for ThreadTlsReservation {").nth(1)
        .expect("unpublished reservations need a Drop path");
    let cleanup = cleanup.split("\n}\n").next().unwrap();
    assert!(cleanup.contains("forget_thread_tls(core::iter::once(self.thread_id));"));

    // The in-kernel fixture registers directly. Its slot must not be
    // installed until after the last step that can refuse the fork.
    let fixture = manager.split("pub fn fork_process_with_context(").nth(1).unwrap();
    let fixture = fixture.split("\n    }").next().unwrap();
    let register = fixture.find("crate::tls::register_thread_tls(child_thread_id, child_tls_block)?;").unwrap();
    let register_end = register + fixture[register..].find(';').unwrap();
    let insert = fixture.find("self.processes.insert(row, child_pid, child_process);").unwrap();
    assert!(register_end < insert && !fixture[register_end..insert].contains('?'),
        "a fixture fork can still fail after registering its child's TLS");
}

/// x86 drops a reclaimed thread's entry in `release_reclaimed_threads`,
/// the release both of x86's reclaim passes end in.
#[test]
fn x86_reclaim_forgets_the_reclaimed_threads() {
    let scheduler = include_str!("../../../kernel/src/task/scheduler.rs");
    let x86 = scheduler
        .find("#[cfg(not(target_arch = \"aarch64\"))]\nfn release_reclaimed_threads(")
        .expect("x86 release_reclaimed_threads");
    let body = &scheduler[x86..];
    let body = &body[..body.find("\n}\n").expect("end of release_reclaimed_threads")];
    let forget = body
        .find("crate::tls::forget_thread_tls(reclaimed_threads.iter().map(|thread| thread.id));")
        .expect("release_reclaimed_threads forgets the reclaimed threads' TLS entries");
    let drop = body.find("drop(reclaimed_threads);").expect("release drops the threads");
    assert!(forget < drop);
    let tls = include_str!("../../../kernel/src/tls.rs");
    assert!(tls.contains("manager.blocks.forget(thread_ids);"));
}
